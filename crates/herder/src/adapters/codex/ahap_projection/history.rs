use super::*;

#[derive(Debug, PartialEq)]
pub(super) enum Source<'a> {
    Native(Option<&'a str>),
    Rollout(usize),
}

pub(super) fn source(cursor: Option<&str>) -> Result<Source<'_>, Fault> {
    let Some(c) = cursor else {
        return Ok(Source::Native(None));
    };
    if let Some(raw) = c.strip_prefix("native.").filter(|s| !s.is_empty()) {
        return Ok(Source::Native(Some(raw)));
    }
    c.strip_prefix("rollout.")
        .and_then(|s| s.parse().ok())
        .map(Source::Rollout)
        .ok_or(INVALID)
}

pub(super) fn native(mut page: Value, cursor: Option<&str>) -> Reply {
    let typed: ItemPage = serde_json::from_value(page.clone()).map_err(|_| BAD)?;
    if typed
        .data
        .iter()
        .any(|r| r.turn_id.trim().is_empty() || r.item.id.trim().is_empty() || r.item.kind.trim().is_empty())
        || page.get("events").is_some()
    {
        return Err(BAD);
    }
    if !page["nextCursor"].is_null() {
        let next = page["nextCursor"].as_str().ok_or(BAD)?;
        if Some(next) == cursor {
            return Err(BAD);
        }
        if !next.is_empty() {
            page["nextCursor"] = json!(format!("native.{next}"));
        }
    }
    Ok(page)
}

#[derive(Default)]
pub(super) struct Log {
    pub metadata: Value,
    pub path: PathBuf,
    pub messages: Vec<Value>,
    pub stop: Value,
}

fn output_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn split_json_literal(raw: &str) -> Option<(&str, &str)> {
    let bytes = raw.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut escaped = false;
    for (i, &byte) in bytes.iter().enumerate().skip(1) {
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            return Some((&raw[..=i], &raw[i + 1..]));
        }
    }
    None
}

fn template_hex_value(value: char) -> Option<u32> {
    match value {
        '0'..='9' => Some(value as u32 - '0' as u32),
        'a'..='f' => Some(value as u32 - 'a' as u32 + 10),
        'A'..='F' => Some(value as u32 - 'A' as u32 + 10),
        _ => None,
    }
}

fn template_hex(chars: &[char], next: &mut usize, digits: usize) -> Option<u32> {
    let mut value = 0_u32;
    for _ in 0..digits {
        value = value
            .checked_mul(16)?
            .checked_add(template_hex_value(*chars.get(*next)?)?)?;
        *next += 1;
    }
    Some(value)
}

fn template_unicode_value(chars: &[char], next: &mut usize) -> Option<u32> {
    if chars.get(*next) != Some(&'{') {
        return template_hex(chars, next, 4);
    }
    *next += 1;
    let start = *next;
    let mut value = 0_u32;
    while let Some(&character) = chars.get(*next) {
        if character == '}' {
            break;
        }
        value = value
            .checked_mul(16)?
            .checked_add(template_hex_value(character)?)?;
        *next += 1;
    }
    if *next == start || chars.get(*next) != Some(&'}') {
        return None;
    }
    *next += 1;
    Some(value)
}

fn template_unicode_char(chars: &[char], next: &mut usize) -> Option<char> {
    let first = template_unicode_value(chars, next)?;
    if (0xD800..=0xDBFF).contains(&first) {
        if chars.get(*next) != Some(&'\\') || chars.get(*next + 1) != Some(&'u') {
            return None;
        }
        *next += 2;
        let second = template_unicode_value(chars, next)?;
        if !(0xDC00..=0xDFFF).contains(&second) {
            return None;
        }
        return char::from_u32(0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00));
    }
    char::from_u32(first)
}

/// Decode the cooked value JavaScript passes for a supported template literal.
/// Interpolations and lone UTF-16 surrogates cannot be represented faithfully.
fn decode_template_literal(raw: &str) -> Option<String> {
    let chars: Vec<_> = raw.chars().collect();
    let mut decoded = String::with_capacity(raw.len());
    let mut next = 0;
    while let Some(&character) = chars.get(next) {
        next += 1;
        match character {
            '`' => return None,
            '$' if chars.get(next) == Some(&'{') => return None,
            '\r' => {
                if chars.get(next) == Some(&'\n') {
                    next += 1;
                }
                decoded.push('\n');
            }
            '\n' => decoded.push('\n'),
            '\\' => {
                let escaped = *chars.get(next)?;
                next += 1;
                match escaped {
                    '\r' => {
                        if chars.get(next) == Some(&'\n') {
                            next += 1;
                        }
                    }
                    '\n' | '\u{2028}' | '\u{2029}' => {}
                    'b' => decoded.push('\u{0008}'),
                    'f' => decoded.push('\u{000c}'),
                    'n' => decoded.push('\n'),
                    'r' => decoded.push('\r'),
                    't' => decoded.push('\t'),
                    'v' => decoded.push('\u{000b}'),
                    '0' => {
                        if chars.get(next).is_some_and(|value| value.is_ascii_digit()) {
                            return None;
                        }
                        decoded.push('\0');
                    }
                    '1'..='9' => return None,
                    'x' => {
                        let value = template_hex(&chars, &mut next, 2)?;
                        decoded.push(char::from_u32(value)?);
                    }
                    'u' => decoded.push(template_unicode_char(&chars, &mut next)?),
                    other => decoded.push(other),
                }
            }
            other => decoded.push(other),
        }
    }
    Some(decoded)
}

/// Codex's JS exec tool can call `tools.apply_patch` with a whole-file patch.
fn exec_apply_patch(input: &str) -> Option<String> {
    let text = input.trim();
    if let Some(rest) = text.strip_prefix("const patch = ") {
        let rest = rest.trim_start();
        let (literal, tail) = split_json_literal(rest)?;
        if tail
            .trim_start()
            .strip_prefix(';')
            .is_some_and(|tail| tail.trim() == "text(await tools.apply_patch(patch))")
        {
            let patch: String = serde_json::from_str(literal).ok()?;
            if patch.starts_with("*** Begin Patch") {
                return Some(patch);
            }
        }
    }
    if let Some(arg) = text
        .strip_prefix("text(await tools.apply_patch(")
        .and_then(|s| s.strip_suffix("))"))
    {
        let arg = arg.trim();
        if let Some(raw) = arg.strip_prefix('`').and_then(|s| s.strip_suffix('`')) {
            let patch = decode_template_literal(raw)?;
            if patch.starts_with("*** Begin Patch") {
                return Some(patch);
            }
        } else if let Some(raw) = arg.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            let patch: String = serde_json::from_str(&format!("\"{raw}\"")).ok()?;
            if patch.starts_with("*** Begin Patch") {
                return Some(patch);
            }
        }
    }
    None
}

fn add_file_path(patch: &str) -> Option<&str> {
    let mut lines = patch.lines();
    if lines.next()? != "*** Begin Patch" {
        return None;
    }
    lines.next()?.strip_prefix("*** Add File: ")
}

fn exec_patch_success(output: &str, patch: &str) -> Option<String> {
    if !output.starts_with("Script completed") {
        return None;
    }
    let body = output.split_once("Output:\n")?.1.trim();
    if serde_json::from_str::<Value>(body).ok() != Some(json!({})) {
        return None;
    }
    let path = add_file_path(patch)?;
    Some(format!("Success. Updated the following files:\nA {path}"))
}

pub(super) fn project(data: &str) -> Result<Log, Fault> {
    let mut log = Log::default();
    let mut turn = Value::Null;
    let mut turn_cwd = Value::Null;
    let mut positions = HashMap::<String, usize>::new();
    for (n, line) in data.lines().enumerate() {
        if line.is_empty() {
            continue;
        }
        let row: Value = serde_json::from_str(line).map_err(|_| BAD)?;
        let p = &row["payload"];
        let item = match (row["type"].as_str(), p["type"].as_str()) {
            (Some("turn_context"), _) | (Some("event_msg"), Some("task_started")) => {
                turn = p["turn_id"].clone();
                turn_cwd = p["cwd"].clone();
                log.stop = Value::Null;
                continue;
            }
            (Some("event_msg"), Some("turn_aborted" | "task_complete" | "turn_complete")) => {
                turn = Value::Null;
                turn_cwd = Value::Null;
                log.stop = if p["type"] == "turn_aborted" && p["turn_id"].is_string() {
                    json!({"id":p["turn_id"],"turnId":p["turn_id"],"reason":p["reason"]})
                } else {
                    Value::Null
                };
                continue;
            }
            (Some("event_msg"), Some("item_completed")) => &p["item"],
            (Some("response_item"), _) => p,
            _ => continue,
        };
        let id = item["call_id"]
            .as_str()
            .or(item["id"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("row-{n}"));
        let mut msg = json!({"id":id,"role":"assistant","parts":[]});
        let explicit = &item["internal_chat_message_metadata_passthrough"]["turn_id"];
        if let Some(t) = explicit.as_str().or(p["turn_id"].as_str()).or(turn.as_str()) {
            msg["turnId"] = json!(t);
        }
        let mut parts = vec![];
        match item["type"].as_str() {
            Some("message") if item["role"] == "assistant" || item["role"] == "user" => {
                msg["role"] = item["role"].clone();
                if item["phase"].is_string() {
                    msg["phase"] = item["phase"].clone();
                }
                let mut texts = vec![];
                for c in item["content"].as_array().ok_or(BAD)? {
                    if let Some(text) = c["text"].as_str() {
                        texts.push(text);
                        parts.push(json!({"type":"text","text":text}));
                    }
                    if let Some(url) = c["image_url"].as_str() {
                        parts.push(json!({"type":"image","imageUrl":url,"fileName":"Изображение"}));
                    }
                }
                if !texts.is_empty() {
                    msg["text"] = json!(texts.join("\n"));
                }
            }
            Some("reasoning" | "Reasoning") => {
                let summary = item.get("summary").unwrap_or(&item["summary_text"]);
                for v in summary
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or(std::slice::from_ref(summary))
                {
                    if let Some(text) = v.as_str().or(v["text"].as_str()) {
                        parts.push(json!({"type":"thinking","text":text}));
                    }
                }
                if parts.is_empty() && item["type"] == "Reasoning" {
                    parts.push(json!({"type":"thinking"}));
                }
            }
            Some("function_call" | "custom_tool_call" | "CommandExecution" | "SubAgentActivity") => {
                let (mut name, mut input) = match item["type"].as_str() {
                    Some("CommandExecution") => ("command", item["command"].clone()),
                    Some("SubAgentActivity") => ("subagent", json!({"id":item["agent_thread_id"],"kind":item["kind"]})),
                    _ => (
                        item["name"].as_str().unwrap_or("tool"),
                        item.get("input").unwrap_or(&item["arguments"]).clone(),
                    ),
                };
                if name == "exec" {
                    if let Some(patch) = input.as_str().and_then(exec_apply_patch) {
                        name = "apply_patch";
                        input = json!(patch);
                    }
                }
                let mut call = json!({"type":"tool_call","name":name,"input":input});
                if let Some(cwd) = turn_cwd.as_str() {
                    call["cwd"] = json!(cwd);
                }
                if let Some(call_id) = item["call_id"].as_str() {
                    call["call_id"] = json!(call_id);
                }
                parts.push(call);

                if let Some(out) = item["aggregated_output"].as_str() {
                    parts.push(json!({"type":"tool_result","name":name,"output":out,"error":item["exit_code"]!=0}));
                }
            }
            Some("function_call_output" | "custom_tool_call_output") => {
                if let Some(&i) = positions.get(&id) {
                    let (name, patch) = {
                        let old = &log.messages[i]["parts"];
                        (
                            old[0]["name"].clone(),
                            old[0]["input"].as_str().map(str::to_owned),
                        )
                    };
                    let mut output = output_text(&item["output"]);
                    if name == "apply_patch" {
                        if let Some(patch) = patch.as_deref() {
                            if let Some(success) = exec_patch_success(&output, patch) {
                                output = success;
                            }
                        }
                    }
                    let old = &mut log.messages[i]["parts"];
                    if old[1].is_null() {
                        let mut result = json!({"type":"tool_result","name":name,"output":output});
                        if let Some(call_id) = item["call_id"].as_str() {
                            result["call_id"] = json!(call_id);
                        }
                        if let Some(at) = row["timestamp"].as_str() {
                            result["timestamp"] = json!(at);
                        }
                        old.as_array_mut().ok_or(BAD)?.push(result);
                    }
                }
                continue;
            }
            _ => continue,
        }
        if parts.is_empty() {
            continue;
        }
        msg["parts"] = Value::Array(parts);
        let i = *positions.entry(id).or_insert(log.messages.len());
        if i == log.messages.len() {
            log.messages.push(msg);
        } else {
            log.messages[i] = msg;
        }
    }
    Ok(log)
}

pub(super) fn tail(rows: &[Value], limit: usize) -> Value {
    let mut chosen: Vec<_> = rows.iter().enumerate().rev().collect();
    chosen.sort_by_key(|(_, m)| m["text"].is_null() && m["parts"][0]["type"] != "image");
    chosen.truncate(limit);
    chosen.sort_by_key(|(i, _)| *i);
    json!(chosen.into_iter().map(|(_, m)| m).collect::<Vec<_>>())
}

pub(super) fn events(rows: &[Value], end: Option<usize>, limit: usize) -> Reply {
    let end = end.unwrap_or(rows.len());
    let start = end.saturating_sub(limit);
    let events: Vec<_> = rows
        .get(start..end)
        .ok_or(INVALID)?
        .iter()
        .map(|m| {
            let kind = if m["parts"][0]["type"] == "tool_call" {
                "tool_call"
            } else {
                "message"
            };
            let author = if m["role"] == "user" { "human" } else { "assistant" };
            let mut e =
                json!({"eventId":m["id"],"nativeEventId":m["id"],"kind":kind,"author":{"kind":author},"payload":m});
            for key in ["text", "turnId"] {
                if m[key].is_string() {
                    e[key] = m[key].clone();
                }
            }
            e
        })
        .collect();
    Ok(json!({"events":events,"nextCursor":(start>0).then(||format!("rollout.{start}"))}))
}

#[cfg(test)]
mod template_literal_tests {
    use super::exec_apply_patch;

    #[test]
    fn template_literal_escapes_match_the_javascript_argument() {
        let input = r#"text(await tools.apply_patch(`*** Begin Patch\n*** Add File: receipt.js\n+const direct = "\\n";\n+const emoji = "\uD83D\uDE00";\n+const hex = "\x41";\n+const tick = "\`";\n+const template = "\${name}";\n*** End Patch`))"#;
        let expected = r#"*** Begin Patch
*** Add File: receipt.js
+const direct = "\n";
+const emoji = "😀";
+const hex = "A";
+const tick = "`";
+const template = "${name}";
*** End Patch"#;
        assert_eq!(exec_apply_patch(input).as_deref(), Some(expected));
    }

    #[test]
    fn template_literal_preserves_raw_unicode_line_separators() {
        let input = "text(await tools.apply_patch(`*** Begin Patch\n*** Add File: receipt.js\n+left\u{2028}right\u{2029}end\n*** End Patch`))";
        let expected = "*** Begin Patch\n*** Add File: receipt.js\n+left\u{2028}right\u{2029}end\n*** End Patch";
        assert_eq!(exec_apply_patch(input).as_deref(), Some(expected));
    }

    #[test]
    fn template_literal_interpolation_is_not_mistaken_for_applied_patch() {
        let input = r#"text(await tools.apply_patch(`*** Begin Patch\n*** Add File: ${path}\n+value\n*** End Patch`))"#;
        assert_eq!(exec_apply_patch(input), None);
    }
}
