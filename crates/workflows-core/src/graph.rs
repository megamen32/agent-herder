//! Inspection graphs for workflow definitions and executions.

use crate::journal::JournalValue;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const GRAPH_OPERATIONS: &[&str] = &[
    "agent", "ask", "browser", "callback", "deliver", "fallback", "git", "herder", "http", "log",
    "mcp", "now", "decide", "phase", "retry", "review", "sleep", "wait",
];

/// A conservative inspection graph. Unknown TypeScript remains one generic
/// code node; only direct calls outside comments and literals become operation nodes.
pub fn definition_graph(name: &str, revision: u64, source: &str) -> Value {
    let mut nodes = vec![json!({
        "id":"code",
        "kind":"code",
        "label":"TypeScript code",
        "opaque":true,
    })];
    let mut edges = Vec::new();
    for (index, (operation, offset)) in direct_workflow_calls(source).into_iter().enumerate() {
        let id = format!("operation-{index}");
        let mut node = json!({
            "id":id,
            "kind":"operation",
            "operation":operation,
            "source_offset":offset,
        });
        if let Some(label) = literal_argument(source, offset) {
            node["label"] = json!(format!("{operation}: {label}"));
        }
        nodes.push(node);
        edges.push(json!({"from":"code","to":id,"kind":"contains"}));
    }
    json!({
        "kind":"definition",
        "workflow":name,
        "revision":revision,
        "nodes":nodes,
        "edges":edges,
        "inspection_only":true,
    })
}

/// Runtime trace without call arguments or values. This keeps secrets and HTTP
/// material out of inspection responses while retaining exact admitted sessions.
pub struct GraphInput<'a> { pub id: &'a str, pub metadata: &'a Value, pub result: &'a Value, pub completed: bool }
pub fn execution_graph_input(run: GraphInput<'_>) -> Value {
    let metadata = run.metadata;
    let result = if run.completed { metadata } else { run.result };
    let journal = result["journal"]
        .as_object()
        .or_else(|| metadata["journal"].as_object());
    let pending = result["pending"]
        .as_array()
        .or_else(|| metadata["pending"].as_array());
    let mut calls = BTreeMap::<String, String>::new();
    if let Some(journal) = journal {
        for key in journal.keys() {
            calls.insert(key.clone(), call_kind(key));
        }
    }
    if let Some(pending) = pending {
        for call in pending {
            if let (Some(key), Some(kind)) = (call["key"].as_str(), call["kind"].as_str()) {
                calls.insert(key.to_owned(), kind.to_owned());
            }
        }
    }
    let mut ordered: Vec<_> = calls.into_iter().collect();
    ordered.sort_by(|(left, _), (right, _)| {
        call_sequence(left)
            .cmp(&call_sequence(right))
            .then_with(|| left.cmp(right))
    });
    let mut nodes: Vec<Value> = Vec::new();
    let mut edges = Vec::new();
    for (index, (key, kind)) in ordered.into_iter().enumerate() {
        let dispatch = result["dispatch"]
            .get(&key)
            .or_else(|| metadata["dispatch"].get(&key));
        let mut node = json!({
            "id":format!("call:{key}"),
            "kind":kind,
            "call_key":key,
            "status":match journal.and_then(|journal| journal.get(&key)) {
                Some(receipt) if serde_json::from_value::<JournalValue>(receipt.clone())
                    .is_ok_and(|receipt| !receipt.is_ok()) => "failed",
                Some(_) => "completed",
                None => "pending",
            },
        });
        if let Some(dispatch) = dispatch
            && let Some(session_ref) = dispatch["session_ref"].as_str()
        {
            node["session_ref"] = json!(session_ref);
            if let Some(native) = dispatch["native_session_id"].as_str() {
                node["native_session_id"] = json!(native);
            }
            if let Some(harness) = dispatch["harness"].as_str() {
                node["harness"] = json!(harness);
            }
            if let Some(remote) = dispatch["remote"].as_bool() {
                node["remote"] = json!(remote);
            }
        }
        if index > 0 {
            edges.push(json!({
                "from":nodes[index - 1]["id"],
                "to":node["id"],
                "kind":"observed_before",
            }));
        }
        nodes.push(node);
    }
    for (index, event) in metadata["events"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        nodes.push(json!({
            "id":format!("event-{index}"),
            "kind":event["kind"],
        }));
    }
    json!({
        "kind":"execution",
        "run_id":run.id,
        "workflow":metadata["workflow"],
        "definition_revision":metadata["definition_revision"],
        "nodes":nodes,
        "edges":edges,
        "child_sessions":child_sessions(metadata, result),
        "inspection_only":true,
    })
}

/// Only confirmed children, not existing sessions given as ask targets.
/// Active runs may retain earlier dispatches in metadata after resuming.
fn child_sessions(metadata: &Value, snapshot: &Value) -> Vec<Value> {
    let mut children = BTreeMap::new();
    let dispatches = [metadata, snapshot]
        .into_iter()
        .filter_map(|value| value["dispatch"].as_object())
        .flat_map(|dispatch| dispatch.values());
    for row in dispatches.chain(std::iter::once(&metadata["leader"])) {
        let Some(reference) = row["session_ref"].as_str().filter(|id| !id.is_empty()) else {
            continue;
        };
        // Cancellation can recover a create receipt before writing created_child.
        if !(row["created_child"] == true
            || (row["created_child"].is_null() && row["create_request"].is_object()))
        {
            continue;
        }
        let child = children.entry(reference).or_insert_with(|| json!({"session_ref":reference}));
        for field in ["native_session_id", "harness"] {
            if let Some(value) = row[field].as_str().filter(|text| !text.is_empty()) {
                child[field] = json!(value);
            }
        }
        if let Some(remote) = row["remote"].as_bool() {
            child["remote"] = json!(remote);
        }
    }
    children.into_values().collect()
}

const LABEL_LIMIT: usize = 80;

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

/// The first argument of the call at `offset` when it is a string literal,
/// for example `phase("Review")` -> `Review`; template interpolations read as `…`.
/// Escapes are decoded and whitespace collapsed; the source is never executed.
pub fn literal_argument(source: &str, offset: usize) -> Option<String> {
    let rest = source.get(offset..)?;
    let rest = rest[rest.find('(')? + 1..].trim_start();
    let mut chars = rest.chars().peekable();
    let quote = chars
        .next()
        .filter(|quote| matches!(quote, '"' | '\'' | '`'))?;
    let mut label = String::new();
    while let Some(character) = chars.next() {
        match character {
            '\\' => label.push(decode_escape(&mut chars)?),
            '$' if quote == '`' && chars.peek() == Some(&'{') => {
                chars.next();
                skip_interpolation(&mut chars, 0)?;
                label.push('…');
            }
            '\n' if quote != '`' => return None,
            character if character == quote => {
                let label = label.split_whitespace().collect::<Vec<_>>().join(" ");
                return (!label.is_empty()).then(|| label.chars().take(LABEL_LIMIT).collect());
            }
            character => label.push(character),
        }
    }
    None
}

/// Decodes one escape after `\`; unknown or invalid code points become U+FFFD.
fn decode_escape(chars: &mut Chars<'_>) -> Option<char> {
    let hex = |digits: String| {
        u32::from_str_radix(&digits, 16)
            .ok()
            .and_then(char::from_u32)
            .unwrap_or(char::REPLACEMENT_CHARACTER)
    };
    Some(match chars.next()? {
        'n' | 'r' | 't' | 'v' | 'f' => ' ',
        'x' => hex(chars.by_ref().take(2).collect()),
        'u' if chars.peek() == Some(&'{') => {
            chars.next();
            hex(chars.by_ref().take_while(|digit| *digit != '}').collect())
        }
        'u' => {
            let high: String = chars.by_ref().take(4).collect();
            let high = u32::from_str_radix(&high, 16).unwrap_or(u32::MAX);
            let mut ahead = chars.clone();
            let low = (0xD800..0xDC00).contains(&high)
                && ahead.next() == Some('\\')
                && ahead.next() == Some('u');
            let low = low
                .then(|| u32::from_str_radix(&ahead.by_ref().take(4).collect::<String>(), 16).ok())
                .flatten()
                .filter(|low| (0xDC00..0xE000).contains(low));
            match low {
                Some(low) => {
                    *chars = ahead;
                    char::from_u32(0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00))
                        .unwrap_or(char::REPLACEMENT_CHARACTER)
                }
                None => char::from_u32(high).unwrap_or(char::REPLACEMENT_CHARACTER),
            }
        }
        other => other,
    })
}

/// Nested template depth past which a label is dropped instead of recursing further.
const NESTING_LIMIT: usize = 16;

/// Skips a `${...}` body (opening brace consumed), ignoring braces inside nested strings.
fn skip_interpolation(chars: &mut Chars<'_>, depth: usize) -> Option<()> {
    if depth >= NESTING_LIMIT {
        return None;
    }
    let mut braces = 1usize;
    while let Some(character) = chars.next() {
        match character {
            '{' => braces += 1,
            '}' if braces == 1 => return Some(()),
            '}' => braces -= 1,
            '"' | '\'' | '`' => skip_string(chars, character, depth)?,
            _ => {}
        }
    }
    None
}

fn skip_string(chars: &mut Chars<'_>, quote: char, depth: usize) -> Option<()> {
    while let Some(character) = chars.next() {
        match character {
            '\\' => {
                chars.next()?;
            }
            '$' if quote == '`' && chars.peek() == Some(&'{') => {
                chars.next();
                skip_interpolation(chars, depth + 1)?;
            }
            character if character == quote => return Some(()),
            _ => {}
        }
    }
    None
}

fn call_sequence(key: &str) -> u64 {
    key.split(':')
        .next()
        .and_then(|value| value.parse().ok())
        .unwrap_or(u64::MAX)
}

fn call_kind(key: &str) -> String {
    key.split_once(':')
        .map_or_else(|| "code".to_owned(), |(_, kind)| kind.to_owned())
}

fn direct_workflow_calls(source: &str) -> Vec<(String, usize)> {
    let bytes = source.as_bytes();
    let mut calls = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\'' | b'"' | b'`' => {
                index = skip_quoted(bytes, index, bytes[index]);
            }
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                index += 2;
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index += 2;
                while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/')
                {
                    index += 1;
                }
                index = (index + 2).min(bytes.len());
            }
            b'/' if regex_starts_at(bytes, index) => {
                index = skip_regex(bytes, index);
            }
            byte if byte == b'_' || byte == b'$' || byte.is_ascii_alphabetic() => {
                let start = index;
                index += 1;
                while index < bytes.len()
                    && (bytes[index] == b'_'
                        || bytes[index] == b'$'
                        || bytes[index].is_ascii_alphanumeric())
                {
                    index += 1;
                }
                let identifier = &source[start..index];
                let mut next = index;
                while bytes.get(next).is_some_and(u8::is_ascii_whitespace) {
                    next += 1;
                }
                if bytes.get(next) == Some(&b'(') && GRAPH_OPERATIONS.contains(&identifier) {
                    calls.push((identifier.to_owned(), start));
                } else if bytes.get(next) == Some(&b'(')
                    && matches!(identifier, "get" | "list" | "set" | "delete")
                    && source[..start].trim_end().ends_with("state.")
                {
                    calls.push((format!("state.{identifier}"), start));
                }
            }
            _ => index += 1,
        }
    }
    calls
}

fn regex_starts_at(bytes: &[u8], index: usize) -> bool {
    bytes[..index]
        .iter()
        .rev()
        .find(|byte| !byte.is_ascii_whitespace())
        .is_none_or(|byte| {
            matches!(
                byte,
                b'=' | b'(' | b'[' | b'{' | b',' | b':' | b';' | b'!' | b'&' | b'|' | b'?'
            )
        })
}

fn skip_regex(bytes: &[u8], mut index: usize) -> usize {
    index += 1;
    let mut character_class = false;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index = (index + 2).min(bytes.len()),
            b'[' => {
                character_class = true;
                index += 1;
            }
            b']' => {
                character_class = false;
                index += 1;
            }
            b'/' if !character_class => {
                index += 1;
                while bytes.get(index).is_some_and(u8::is_ascii_alphabetic) {
                    index += 1;
                }
                return index;
            }
            _ => index += 1,
        }
    }
    index
}

fn skip_quoted(bytes: &[u8], mut index: usize, quote: u8) -> usize {
    index += 1;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index = (index + 2).min(bytes.len());
        } else if bytes[index] == quote {
            return index + 1;
        } else {
            index += 1;
        }
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completed_reads_metadata_and_sequenced_errors_remain_failures() {
        let metadata = json!({"workflow":"sample","journal":{"1:http":{"settlement":{"order":1,"result":{"ok":false,"error":"failure","rev":4,"issued_rev":2}}}}});
        let result = json!({"journal":{"2:ask":{"ok":true,"value":1}}});
        for (completed, expected_kind, expected_status) in [(true, "http", "failed"), (false, "ask", "completed")] {
            let output = execution_graph_input(GraphInput { id:"run", metadata:&metadata, result:&result, completed });
            assert_eq!(output["nodes"][0]["kind"], expected_kind);
            assert_eq!(output["nodes"][0]["status"], expected_status);
        }
    }

    #[test]
    fn child_sessions_are_exact_deduplicated_and_not_guest_output() {
        let metadata = json!({
            "dispatch": {
                "early":{"session_ref":"session:a","created_child":true,"sent_prompt":"secret"},
                "external":{"session_ref":"session:external","created_child":false},
                "unconfirmed":{"created_child":true}
            },
            "leader":{"created_child":true,"session_ref":"session:leader","prompt":"secret"}
        });
        let result = json!({"dispatch":{
            "continued":{"session_ref":"session:a","created_child":true,"native_session_id":"a","harness":"codex","remote":false},
            "new":{"session_ref":"session:b","create_request":{},"remote":true}
        }});
        for (completed, expected) in [(false, json!([
            {"session_ref":"session:a","native_session_id":"a","harness":"codex","remote":false},
            {"session_ref":"session:b","remote":true},
            {"session_ref":"session:leader"}
        ])), (true, json!([{"session_ref":"session:a"}, {"session_ref":"session:leader"}]))] {
            let graph = execution_graph_input(GraphInput { id:"run", metadata:&metadata, result:&result, completed });
            assert_eq!(graph["child_sessions"], expected);
        }
    }

    #[test]
    fn graph_ignores_calls_inside_literals_comments_and_regex() {
        let source = r#"const a = 'ask()'; // deliver()
    const b = /http\(/; mcp('x');"#;
        let graph = definition_graph("sample", 1, source);
        assert_eq!(graph["nodes"].as_array().unwrap().len(), 2);
        assert_eq!(graph["nodes"][1]["operation"], "mcp");
    }

    #[test]
    fn literal_argument_labels_only_plain_string_literals() {
        for (source, expected) in [
            (r#"phase("Review PR")"#, Some("Review PR")),
            ("phase( 'it\\'s' )", Some("it's")),
            ("agent(`multi\n  line`)", Some("multi line")),
            ("agent(`hi ${name} in ${repo({a})}!`)", Some("hi … in …!")),
            ("agent(prompt)", None),
            ("agent(\"\")", None),
            ("agent(\"open", None),
            ("log(\"a\nb\")", None),
            (r#"phase("Review\nPR")"#, Some("Review PR")),
            (r#"phase("caf\u00e9 \u{1F600} \x41")"#, Some("café 😀 A")),
            (r#"phase("bad \uZZZZ")"#, Some("bad \u{FFFD}")),
            (r#"phase("\uD83D\uDE00 ok")"#, Some("😀 ok")),
            (r#"phase("\uD83D alone")"#, Some("\u{FFFD} alone")),
            (r#"agent(`hi ${"}"} tail`)"#, Some("hi … tail")),
            (r#"agent(`hi ${"{"} tail`)"#, Some("hi … tail")),
            (r#"agent(`a ${`x ${y}`} b`)"#, Some("a … b")),
        ] {
            assert_eq!(literal_argument(source, 0).as_deref(), expected, "{source}");
        }
        let deep = format!(
            "agent(`a {}{} b`)",
            "${`".repeat(10_000),
            "`}".repeat(10_000)
        );
        assert_eq!(literal_argument(&deep, 0), None);
        let long = format!("phase(\"{}\")", "x".repeat(200));
        assert_eq!(
            literal_argument(&long, 0).map(|label| label.len()),
            Some(LABEL_LIMIT)
        );
    }

    #[test]
    fn definition_graph_labels_operations_from_their_literal_argument() {
        let graph = definition_graph("sample", 1, "await phase(\"Start\");\nawait agent(task);");
        assert_eq!(graph["nodes"][1]["label"], "phase: Start");
        assert!(graph["nodes"][2].get("label").is_none());
    }
}
