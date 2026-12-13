//! One ACP child per explicitly configured AHAP profile.
use super::ahap_contract::{Params, PermissionResponse};
use serde_json::{Value, json};
mod runtime;
pub use runtime::serve;
#[cfg(test)]
mod tests;

fn methods(caps: &Value, permissions: bool) -> Vec<&'static str> {
    let mut names =
        vec!["init", "subscribeEvents", "pollEvents", "sendMessage", "stopSession", "cancelTurn", "changeModel"];
    if permissions {
        names.push("respondPermission");
    }
    if caps["sessionCapabilities"]["list"].is_object() {
        names.extend(["listSessions", "getSession"]);
    }
    if caps["loadSession"] == true {
        names.extend(["resumeSession", "getSessionMessages"]);
    }
    names
}

#[derive(Debug, PartialEq)]
enum Interrupt {
    Cancel,
    Resolve,
    Reject,
}

fn interrupt(method: &str, p: &Params, active: Option<&Value>, permission: Option<&str>) -> Interrupt {
    let Some(options) = active else { return Interrupt::Reject };
    match method {
        "cancelTurn" | "stopSession"
            if p.input_message_id.is_none() && p.input_id.as_ref().is_none_or(|i| options["inputId"] == i.as_str()) =>
        {
            Interrupt::Cancel
        }
        "respondPermission"
            if p.remember != Some(true)
                && permission.is_some()
                && permission == p.permission_id.as_deref()
                && p.response.is_some() =>
        {
            Interrupt::Resolve
        }
        _ => Interrupt::Reject,
    }
}

fn accepts(f: &Value, key: &str, method: &str, cancelled: bool) -> bool {
    !cancelled
        && f["params"]["sessionId"] == key
        && match f["method"].as_str() {
            Some("session/request_permission") => method == "sendMessage" && (f["id"].is_string() || f["id"].is_i64()),
            Some("session/update") => f.get("id").is_none() && f["params"]["update"].is_object(),
            _ => false,
        }
}

fn native<'a>(prefix: &str, id: &'a str) -> Option<&'a str> {
    let key = if id.starts_with("acp:") { id.strip_prefix(prefix)? } else { id };
    (!key.trim().is_empty()).then_some(key)
}

fn request(method: &str, id: &str, p: &Params, cwd: &str, config: bool) -> Option<(&'static str, Value)> {
    let opts = p.options.as_ref().unwrap_or(&Value::Null);
    Some(match method {
        "getSession" => ("session/list", json!({})),
        "listSessions" => {
            ("session/list", if opts["cwd"].is_string() { json!({"cwd":opts["cwd"]}) } else { json!({}) })
        }
        "resumeSession" | "getSessionMessages" => ("session/load", json!({"sessionId":id,"cwd":cwd,"mcpServers":[]})),
        "changeModel" if config => {
            ("session/set_config_option", json!({"sessionId":id,"configId":"model","value":p.model}))
        }
        "changeModel" => ("session/set_model", json!({"sessionId":id,"modelId":p.model})),
        "sendMessage"
            if opts.as_object()?.keys().all(|k| matches!(k.as_str(), "message" | "queue" | "inputId" | "origin")) =>
        {
            ("session/prompt", json!({"sessionId":id,"prompt":[{"type":"text","text":opts["message"]}]}))
        }
        _ => return None,
    })
}

fn sessions(result: &Value, prefix: &str, harness: &str, host: &str, opts: &Value, now: &str) -> Option<Value> {
    let mut rows = vec![];
    for row in result["sessions"].as_array()? {
        let id = row["sessionId"].as_str().filter(|s| !s.trim().is_empty())?;
        let cwd = row["cwd"].as_str().filter(|s| s.starts_with('/'))?;
        if opts["cwd"].is_string() && opts["cwd"] != cwd {
            continue;
        }
        rows.push(json!({"id":format!("{prefix}{id}"),"harness":harness,"hostId":host,"cwd":cwd,
            "status":"idle","needsPermission":false,"title":row["title"].as_str().unwrap_or(id),
            "lastActivity":row["updatedAt"].as_str().unwrap_or(now)}));
        if opts["limit"].as_u64() == Some(rows.len() as u64) {
            break;
        }
    }
    Some(Value::Array(rows))
}

fn lookup(rows: &Value, id: &str, partial: bool) -> Option<Value> {
    if partial { return None; }
    let mut matches = rows.as_array()?.iter().filter(|row| row["id"] == id);
    let row = matches.next().cloned().unwrap_or_default();
    matches.next().is_none().then_some(row)
}

fn update(rows: &mut Vec<Value>, id: &str, p: &Value) {
    if p["sessionId"] != id {
        return;
    }
    let u = &p["update"];
    let (role, part) = match u["sessionUpdate"].as_str() {
        Some(k @ ("user_message_chunk" | "agent_message_chunk")) if u["content"]["text"].is_string() => (
            if k.starts_with("user") { "user" } else { "assistant" },
            json!({"type":"text","text":u["content"]["text"]}),
        ),
        Some("tool_call") => (
            "assistant",
            json!({"type":"tool_call","name":u["title"].as_str().unwrap_or("tool"),"input":u["rawInput"]}),
        ),
        Some("tool_call_update") if !u["rawOutput"].is_null() => (
            "assistant",
            json!({"type":"tool_result",
            "output":u["rawOutput"].as_str().map(str::to_owned).unwrap_or_else(||u["rawOutput"].to_string()),"error":u["status"]=="failed"}),
        ),
        _ => return,
    };
    if rows.last().is_none_or(|m| m["role"] != role) {
        rows.push(json!({"role":role,"id":format!("{id}:{}",rows.len()),"parts":[],"text":""}));
    }
    let row = rows.last_mut().unwrap();
    if let (Some(text), Value::String(body)) = (part["text"].as_str(), &mut row["text"]) {
        body.push_str(text);
    }
    row["parts"].as_array_mut().unwrap().push(part);
}

fn control(method: &str, result: &Value) -> Value {
    if method == "sendMessage" && result["stopReason"] != "end_turn" {
        json!({"ok":false,"error":"ACP prompt stopped"})
    } else {
        json!({"ok":true})
    }
}

fn fallback(method: &str, frame: &Value, tried: bool) -> bool {
    method == "changeModel" && !tried && frame.get("result").is_none() && frame["error"]["code"] == -32601
}

fn answer(frame: &Value, response: Option<PermissionResponse>) -> Value {
    let kind = match response {
        Some(PermissionResponse::Allow) => "allow_once",
        Some(PermissionResponse::Deny) => "reject_once",
        None => "",
    };
    let mut outcome = json!({"outcome":"cancelled"});
    if !kind.is_empty()
        && let Some(options) = frame["params"]["options"].as_array()
        && let Some(option) = options.iter().find(|o| o["kind"] == kind)
        && let Some(id) = option["optionId"].as_str().filter(|s| !s.is_empty())
        && options.iter().filter(|o| o["optionId"] == id).count() == 1
    {
        outcome = json!({"outcome":"selected","optionId":id});
    }
    json!({"jsonrpc":"2.0","id":frame["id"],"result":{"outcome":outcome}})
}
