use super::*;
#[cfg(test)]
#[path = "graph_tests.rs"]
mod tests;

const GRAPH_OPERATIONS: &[&str] = &[
    "agent", "ask", "browser", "callback", "deliver", "fallback", "git", "herder", "http", "log",
    "mcp", "now", "phase", "retry", "review", "sleep", "wait",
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
pub(super) struct GraphInput<'a> { pub id: &'a str, pub metadata: &'a Value, pub result: &'a Value, pub completed: bool }
pub(super) fn execution_graph_input(run: GraphInput<'_>) -> Value {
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
        "inspection_only":true,
    })
}

const LABEL_LIMIT: usize = 80;

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

/// The first argument of the call at `offset` when it is a string literal,
/// for example `phase("Review")` -> `Review`; template interpolations read as `…`.
/// Escapes are decoded and whitespace collapsed; the source is never executed.
pub(super) fn literal_argument(source: &str, offset: usize) -> Option<String> {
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


pub fn execution_graph(run: &JobRecord) -> Value {
    execution_graph_input(GraphInput { id: &run.id, metadata: run.metadata.as_ref().unwrap_or(&Value::Null), result: run.result.as_ref().unwrap_or(&Value::Null), completed: run.state == JobState::Completed })
}
