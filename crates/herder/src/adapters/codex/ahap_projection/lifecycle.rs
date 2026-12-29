use super::super::connection::CodexConnection;
use super::*;
use crate::adapters::ahap_contract::{CreateSessionOptions, NativeSessionSettings};
use serde::Deserialize;
use std::time::Instant;
mod quota;
mod turns;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Owner {
    modes: HashMap<String, &'static str>,
    pending: HashMap<String, Vec<Value>>,
}

const REFUSED: Fault = Fault {
    code: -32602,
    message: "Unsupported or unsafe Codex operation",
    data: None,
};

fn unknown(id: &str) -> Fault {
    Fault {
        code: -32001,
        message: "Codex mutation unconfirmed; do not retry",
        data: Some(json!({"effect":"unknown","nonRetryable":true,"sessionId":id})),
    }
}

fn mode(s: &Value) -> Option<&'static str> {
    if s.get("activePermissionProfile") != Some(&Value::Null) {
        return None;
    }
    let sandbox = s.get("sandboxPolicy").unwrap_or(&s["sandbox"]);
    match (s["approvalPolicy"].as_str()?, sandbox["type"].as_str()?) {
        ("never", "dangerFullAccess") => Some("fullAuto"),
        ("on-request", "workspaceWrite") => Some("default"),
        _ => None,
    }
}

fn settings(s: &Value) -> Reply {
    let field = |key: &str| s.get(key).unwrap_or(&s["thread"][key]);
    let tier = match field("serviceTier") {
        Value::Null => Value::Null,
        v if v == "default" || v == "normal" => json!("normal"),
        v if v == "priority" || v == "fast" => json!("fast"),
        _ => return Err(BAD),
    };
    let out = json!({"model":field("model"),"reasoningEffort":field("reasoningEffort"),
        "serviceTier":tier,"approvalPolicy":s["approvalPolicy"],
        "sandbox":s.get("sandboxPolicy").unwrap_or(&s["sandbox"])});
    NativeSessionSettings::deserialize(&out).map_err(|_| BAD)?;
    Ok(out)
}

fn start(o: &Value) -> Reply {
    CreateSessionOptions::deserialize(o).map_err(|_| REFUSED)?;
    let fields = o.as_object().ok_or(REFUSED)?;
    if fields.keys().any(|k| {
        !matches!(
            k.as_str(),
            "name" | "cwd" | "model" | "serviceTier" | "reasoningEffort" | "fullAccess"
        )
    }) || fields.values().any(Value::is_null)
        || o["model"].as_str().is_some_and(|s| s.trim().is_empty())
    {
        return Err(REFUSED);
    }
    let mut args = json!({"cwd":o["cwd"],"serviceTier":if o["serviceTier"]=="fast" {"fast"} else {"default"}});
    if let Some(model) = o.get("model") {
        args["model"] = model.clone();
    }
    if let Some(effort) = o.get("reasoningEffort") {
        args["config"] = json!({"model_reasoning_effort":effort});
    }
    if o["fullAccess"] == true {
        args["approvalPolicy"] = json!("never");
        args["sandbox"] = json!("danger-full-access");
    }
    Ok(args)
}

fn created(s: &Value, o: &Value, host: &str) -> Reply {
    let mut out = session(&s["thread"], host, None)?;
    let effective = settings(s)?;
    if out["cwd"] != o["cwd"]
        || out["id"]
            .as_str()
            .is_none_or(|id| id.len() > 512 || id.chars().any(char::is_control))
        || !effective["sandbox"]["type"].is_string()
        || effective["approvalPolicy"].is_null()
        || (o["fullAccess"] != true && effective["sandbox"]["type"] == "dangerFullAccess")
        || effective["serviceTier"] == "fast" && o["serviceTier"] != "fast"
        || s["thread"]["ephemeral"] == true
        || (o["fullAccess"] == true && mode(s) != Some("fullAuto"))
        || ["model", "serviceTier", "reasoningEffort"]
            .iter()
            .any(|&k| o.get(k).is_some_and(|v| v != &effective[k]))
    {
        return Err(BAD);
    }
    if effective["model"].is_string() {
        out["model"] = effective["model"].clone();
    }
    out["meta"]["effectiveSettings"] = effective;
    out["title"] = o["name"].clone();
    Ok(out)
}

fn safe(t: &Value, archive: bool) -> bool {
    let s = &t["status"];
    let status = s["type"].as_str().or(s.as_str());
    (matches!(status, Some("idle" | "stopped" | "completed" | "interrupted"))
        || archive && status == Some("notLoaded"))
        && (archive || t["canAcceptDirectInput"] != false)
        && s.get("activeFlags")
            .is_none_or(|f| f.as_array().is_some_and(Vec::is_empty))
}

fn update(o: &Value, id: &str) -> Reply {
    if o.as_object().is_none_or(|m| m.len() != 1) {
        return Err(REFUSED);
    }
    let (approval, sandbox) = match o["mode"].as_str() {
        Some("default") => ("on-request", "workspaceWrite"),
        Some("fullAuto") => ("never", "dangerFullAccess"),
        _ => return Err(REFUSED),
    };
    Ok(json!({"threadId":id,"approvalPolicy":approval,"sandboxPolicy":{"type":sandbox}}))
}

fn observe(owner: &mut Owner, events: Vec<Value>) {
    for event in events {
        let p = &event["params"];
        let Some(id) = p["threadId"].as_str() else {
            continue;
        };
        match event["method"].as_str() {
            Some("thread/settings/updated") if owner.modes.contains_key(id) => {
                owner.modes.remove(id);
                if let Some(m) = mode(&p["threadSettings"]) {
                    owner.modes.insert(id.into(), m);
                }
            }
            Some("serverRequest/resolved") => {
                if let Some(rows) = owner.pending.get_mut(id) {
                    rows.retain(|row| row["id"] != p["requestId"].to_string().trim_matches('"'));
                }
            }
            Some(method) if event.get("id").is_some() => {
                let key = event["id"].to_string();
                owner
                    .pending
                    .entry(id.into())
                    .or_default()
                    .push(json!({"id":key.trim_matches('"'),"nativeMethod":method,"canRespond":false}));
            }
            _ => (),
        }
    }
}

type Port<'a> = dyn FnMut(&str, Value) -> (Reply, Vec<Value>) + 'a;

struct Edge<'a> {
    send: &'a mut Port<'a>,
    owner: &'a mut Owner,
}

impl Edge<'_> {
    fn rpc(&mut self, method: &str, args: Value) -> Reply {
        let (result, events) = (self.send)(method, args);
        observe(self.owner, events);
        result
    }

    fn read(&mut self, id: &str) -> Reply {
        let r = self.rpc("thread/read", json!({"threadId":id,"includeTurns":false}))?;
        if r["thread"]["id"] != id {
            return Err(BAD);
        }
        Ok(r["thread"].clone())
    }

    fn name(&mut self, id: &str, title: &str) -> Result<(), Fault> {
        let ack = self.rpc("thread/name/set", json!({"threadId":id,"name":title}))?;
        if ack != json!({}) || self.read(id)?["name"] != title {
            return Err(BAD);
        }
        Ok(())
    }
}

// Some apparently read-like lifecycle methods actually resume or mutate a
// native session. Windows currently has no proven owner execution transport.
#[cfg(any(windows, test))]
fn windows_read_only_lifecycle(method: &str) -> bool {
    matches!(method, "getMessageAdmission" | "getCoordinationMessageAdmission" | "getPermissionState")
}

pub(super) fn run(conn: &mut CodexConnection, owner: &mut Owner, host: &str, call: &Call) -> Reply {
    #[cfg(windows)]
    if !windows_read_only_lifecycle(call.method()) {
        return Err(REFUSED);
    }
    let home = conn.code_home().to_owned();
    let deadline = Instant::now() + TIMEOUT;
    observe(owner, conn.take_notifications());
    let mut send = |method: &str, args: Value| {
        let result = (|| {
            if matches!(method, "thread/start" | "thread/resume" | "turn/start" | "turn/steer") {
                quota::check(call, method, || {
                    let remaining = deadline.checked_duration_since(Instant::now())?;
                    conn.request("account/rateLimits/read", json!({}), remaining).ok()
                })?;
            }
            let remaining = deadline.checked_duration_since(Instant::now()).ok_or(BAD)?;
            let ack = conn.request(method, args, remaining).map_err(|_| BAD)?;
            if method == "thread/settings/update" {
                if ack != json!({}) {
                    return Err(BAD);
                }
                return conn
                    .wait_thread_settings(
                        call.params.id.as_deref().ok_or(BAD)?,
                        deadline.saturating_duration_since(Instant::now()),
                    )
                    .ok_or(BAD);
            }
            Ok(ack)
        })();
        (result, conn.take_notifications())
    };
    let edge = Edge { send: &mut send, owner };
    if matches!(call.method(),
        "sendMessage" | "sendActiveMessage" | "stopTurn" | "resumeSession"
        | "getMessageAdmission" | "getCoordinationMessageAdmission"
    ) {
        return turns::run(edge, &home, call);
    }
    execute(edge, host, call, &chrono::Utc::now().to_rfc3339())
}

fn execute(mut e: Edge<'_>, host: &str, call: &Call, now: &str) -> Reply {
    let o = call.params.options.as_ref().unwrap_or(&Value::Null);
    let method = call.method();
    if method == "createSession" {
        let s = e.rpc("thread/start", start(o)?)
            .map_err(|err| if err.data.is_some() { err } else { unknown("") })?;
        let id = s["thread"]["id"].as_str().unwrap_or_default();
        let out = created(&s, o, host).map_err(|_| unknown(id))?;
        if let Some(m) = mode(&s) {
            e.owner.modes.insert(id.into(), m);
        }
        if e.name(id, o["name"].as_str().ok_or(REFUSED)?).is_err() {
            e.owner.modes.remove(id);
            return Err(unknown(id));
        }
        return Ok(out);
    }
    let id = call.params.id.as_deref().ok_or(REFUSED)?;
    let change = if method == "setPermissions" {
        if !e.owner.modes.contains_key(id) || e.owner.pending.get(id).is_some_and(|p| !p.is_empty()) {
            return Err(REFUSED);
        }
        Some(update(o, id)?)
    } else {
        None
    };
    if change.is_some() || method == "getSessionSettings" {
        let page = e.rpc("thread/loaded/list", json!({"limit":200}))?;
        let ids = page["data"].as_array().ok_or(BAD)?;
        if !ids.iter().any(|x| x == id)
            || ids.iter().any(|x| {
                x.as_str()
                    .is_none_or(|s| s.is_empty() || s.len() > 512 || s.chars().any(char::is_control))
            })
        {
            return Err(REFUSED);
        }
    }
    let t = e.read(id)?;
    let pending = e.owner.pending.get(id).map(Vec::as_slice).unwrap_or_default();
    let current = e.owner.modes.get(id);
    #[cfg(unix)]
    let allowed = current.is_some() && pending.is_empty() && safe(&t, false);
    #[cfg(windows)]
    let allowed = false;
    let ok = json!({"ok":true,"sessionId":id});
    match method {
        "renameSession" => {
            if o.get("expectedPriorTitle").is_some() { return Err(REFUSED); }
            let title = o["title"].as_str().ok_or(REFUSED)?.trim();
            e.name(id, title).map_err(|_| unknown(id))?;
            Ok(json!({"ok":true,"sessionId":id,"title":title,"previousTitle":t["name"]}))
        }
        "archiveSession" if pending.is_empty() && safe(&t, true) => {
            e.owner.modes.remove(id);
            let ack = e
                .rpc("thread/archive", json!({"threadId":id}))
                .map_err(|_| unknown(id))?;
            (ack == json!({})).then_some(ok).ok_or_else(|| unknown(id))
        }
        "getSessionSettings" => {
            let provider = t["modelProvider"]
                .as_str()
                .filter(|v| !v.trim().is_empty())
                .ok_or(BAD)?;
            let s = e.rpc(
                "thread/resume",
                json!({"threadId":id,"excludeTurns":true,"modelProvider":provider}),
            )?;
            if s["thread"]["id"] != id {
                return Err(BAD);
            }
            if mode(&s) != e.owner.modes.get(id).copied() {
                e.owner.modes.remove(id);
            }
            settings(&s)
        }
        "getPermissionState" => {
            let mut state = json!({"target":{"hostId":host,"harness":"codex","sessionId":id},"scope":"session",
                "canSetMode":allowed,"supportedModes":[],"pendingRequests":pending,"observedAt":now});
            if let Some(m) = current {
                state["currentMode"] = json!(m);
                #[cfg(unix)]
                { state["supportedModes"] = json!(["default", "fullAuto"]); }
            }
            Ok(state)
        }
        "setPermissions" if allowed => {
            e.owner.modes.remove(id);
            let event = e
                .rpc("thread/settings/update", change.ok_or(REFUSED)?)
                .map_err(|_| unknown(id))?;
            if event["method"] != "thread/settings/updated" || event["params"]["threadId"] != id {
                return Err(unknown(id));
            }
            let m = mode(&event["params"]["threadSettings"])
                .filter(|m| o["mode"] == *m)
                .ok_or_else(|| unknown(id))?;
            e.owner.modes.insert(id.into(), m);
            Ok(ok)
        }
        _ => Err(REFUSED),
    }
}

#[cfg(test)]
mod portable_lifecycle_gate_tests {
    use super::*;
    #[test]
    fn read_only_windows_lifecycle_does_not_resume_or_mutate() {
        for method in ["getPermissionState","getMessageAdmission","getCoordinationMessageAdmission"] {
            assert!(windows_read_only_lifecycle(method));
        }
        for method in ["getSessionSettings","createSession","renameSession","archiveSession",
            "setPermissions","resumeSession","sendMessage","sendActiveMessage","stopTurn"] {
            assert!(!windows_read_only_lifecycle(method),"{method}");
        }
    }
}
