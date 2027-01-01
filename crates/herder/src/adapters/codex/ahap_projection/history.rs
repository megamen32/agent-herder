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
                let (name, input) = match item["type"].as_str() {
                    Some("CommandExecution") => ("command", item["command"].clone()),
                    Some("SubAgentActivity") => ("subagent", json!({"id":item["agent_thread_id"],"kind":item["kind"]})),
                    _ => (
                        item["name"].as_str().unwrap_or("tool"),
                        item.get("input").unwrap_or(&item["arguments"]).clone(),
                    ),
                };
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
                    let old = &mut log.messages[i]["parts"];
                    let name = old[0]["name"].clone();
                    if old[1].is_null() {
                        let mut result = json!({"type":"tool_result","name":name,"output":item["output"].as_str().unwrap_or_default()});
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
