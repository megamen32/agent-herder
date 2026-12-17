//! Offline cutover: sealed JSON inventory -> the selected native MCP authority.
#[path = "../adapters/acp/stdio.rs"]
mod stdio;
use herder::mcp::catalog::{self, TimerTrigger, WaitBinding, WaitKind};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path, process::Command, time::Duration};

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct Address {
    harness: String,
    session_id: String,
    host_id: Option<String>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct Legacy {
    id: String,
    owner: Address,
    message: String,
    dependencies: Vec<Address>,
    scheduled_at: Option<String>,
    trigger: Option<Value>,
    expires_at: Option<String>,
    human_request_id: Option<String>,
    #[serde(default)]
    dependency_turns: BTreeMap<String, String>,
    completed: BTreeMap<String, Value>,
}

fn active(name: &str, bytes: &[u8]) -> Result<Option<Legacy>> {
    let row: Value = serde_json::from_slice(bytes).map_err(|_| "invalid JSON")?;
    let id = row["id"].as_str().ok_or("missing id")?;
    if name != format!("{id}.json")
        || !id.strip_prefix("wait_").is_some_and(|s| {
            s.len() == 32
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
    {
        return Err("invalid wait identity");
    }
    match row["state"].as_str() {
        Some("waiting")
            if row.get("delivery").is_none()
                && row.get("migration").is_none()
                && row.get("canonical").is_none() => {}
        Some(
            "resumed" | "cancelled" | "delivery_failed" | "delivery_blocked" | "delivery_unknown"
            | "dispatching" | "waiting",
        ) => return Ok(None),
        _ => return Err("unrecognized wait state"),
    }
    let w: Legacy = serde_json::from_value(row).map_err(|_| "invalid wait")?;
    if w.message.trim().is_empty()
        || w.dependencies.len() > 32
        || w.trigger.is_some() != w.dependencies.is_empty()
        || w.scheduled_at.is_some() != w.trigger.is_some()
    {
        return Err("invalid wait condition");
    }
    Ok(Some(w))
}

fn resolved(a: &Address, result: &Value) -> Result<String> {
    let owner = &result["owner"];
    if result["complete"] != true
        || owner["harness"] != a.harness
        || owner["native_session_id"] != a.session_id
        || a.host_id
            .as_ref()
            .is_some_and(|host| owner["node_ref"] != *host)
        || ["node_ref", "instance_ref"]
            .iter()
            .any(|k| owner[k].as_str().is_none_or(str::is_empty))
    {
        return Err("owner not proven");
    }
    result["session_ref"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or("missing session")
}

fn registration(w: Legacy, session: String, refs: Vec<String>) -> Result<Value> {
    if refs.len() != w.dependencies.len() {
        return Err("missing dependency");
    }
    let mut turns = BTreeMap::new();
    for (a, r) in w.dependencies.iter().zip(&refs) {
        let key = json!([a.harness, a.session_id]).to_string();
        let captured = w.dependency_turns.get(&key).map(String::as_str);
        let completed = w.completed.get(&key).and_then(|v| v["turnId"].as_str());
        if captured.is_some() && completed.is_some() && captured != completed {
            return Err("conflicting turn evidence");
        }
        if let Some(turn) = captured.or(completed) {
            turns.insert(r.clone(), turn.into());
        } else if w.completed.contains_key(&key) {
            return Err("unproven completed turn");
        }
    }
    let binding = (w.expires_at.is_some() || w.human_request_id.is_some() || !turns.is_empty())
        .then_some(WaitBinding {
            expires_at: w.expires_at,
            human_request_id: w.human_request_id,
            turns,
        });
    let kind = if let Some(at) = w.scheduled_at {
        // A relative delay was already resolved by the old writer.
        match w.trigger.as_ref().and_then(|t| t["kind"].as_str()) {
            Some("at" | "delay") => {}
            _ => return Err("invalid trigger"),
        }
        WaitKind::Scheduled {
            trigger: TimerTrigger::At { at },
            binding,
        }
    } else {
        WaitKind::Sessions {
            dependencies: refs,
            binding,
        }
    };
    let args = json!({"session_ref":session,"request_key":format!("resume-after:{}",w.id),"kind":kind,"wake_message":w.message});
    catalog::dispatch("wait_register", args.clone()).map_err(|_| "invalid wait registration")?;
    Ok(args)
}

fn call(rpc: &mut stdio::Rpc, name: &str, args: Value) -> Result<Value> {
    let result = rpc
        .request("tools/call", json!({"name":name,"arguments":args}), |_| {})
        .map_err(|_| "no receipt; reconcile before retry")?;
    if result["isError"] == true {
        if let Some(code) = result["structuredContent"]["code"].as_str() {
            eprintln!("{name}: {code:?}");
        }
        return Err("authority refused operation; check quarantine and bindings");
    }
    result
        .get("structuredContent")
        .cloned()
        .ok_or("no structured receipt")
}

fn resolve(rpc: &mut stdio::Rpc, a: &Address) -> Result<String> {
    use herder::local_owner::owner_enroll::profiles::{WEB_HOST, profile};
    if profile(&a.harness).web_inventory && a.host_id.as_deref() == Some(WEB_HOST) {
        return Ok(format!("{WEB_HOST}:{}", a.session_id));
    }
    let mut args = json!({"harness":a.harness,"native_session_id":a.session_id});
    if let Some(host) = &a.host_id {
        args["node_ref"] = json!(host)
    }
    resolved(a, &call(rpc, "session_resolve", args)?)
}

fn inventory(dir: &Path) -> Result<Vec<Legacy>> {
    let meta = dir.symlink_metadata().map_err(|_| "missing inventory")?;
    if !meta.is_dir() || !meta.permissions().readonly() {
        return Err("seal the drained directory first");
    }
    let mut waits = vec![];
    for entry in fs::read_dir(dir).map_err(|_| "unreadable inventory")? {
        let path = entry.map_err(|_| "unreadable entry")?.path();
        let meta = path.symlink_metadata().map_err(|_| "missing entry")?;
        if !meta.is_file() || !meta.permissions().readonly() || meta.len() > 1024 * 1024 {
            return Err("not a sealed wait file");
        }
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("invalid filename")?;
        if let Some(w) = active(
            name,
            &fs::read(path.as_path()).map_err(|_| "cannot read wait")?,
        )? {
            waits.push(w)
        } else {
            eprintln!("{name}: retained, no registration")
        }
    }
    waits.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(waits)
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let dir = args
        .next()
        .ok_or("usage: import_waits SEALED_DIRECTORY MCP_COMMAND [ARGS...]")?;
    let mut cmd = Command::new(args.next().ok_or("missing native MCP command")?);
    cmd.args(args);
    let rows = inventory(Path::new(&dir))?;
    if rows.is_empty() {
        return Ok(());
    }
    let mut rpc = stdio::Rpc::open(cmd, Duration::from_secs(60)).map_err(|_| "cannot start MCP")?;
    rpc.request("initialize",json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"import-waits","version":"1"}}),|_|{}).map_err(|_|"initialize failed")?;
    rpc.notify("notifications/initialized", json!({}))
        .map_err(|_| "initialize failed")?;
    for w in rows {
        eprintln!("{}: resolving", w.id);
        let session = resolve(&mut rpc, &w.owner)?;
        let refs = w
            .dependencies
            .iter()
            .map(|a| resolve(&mut rpc, a))
            .collect::<Result<_>>()?;
        let args = registration(w, session, refs)?;
        let result = call(&mut rpc, "wait_register", args.clone())?;
        if result["rule_ref"]
            .as_str()
            .is_none_or(|id| !id.starts_with("wait-rule:"))
            || !result["status"].is_string()
            || result["request_key"] != args["request_key"]
            || result["session_ref"] != args["session_ref"]
            || result["rule"]["wake_message"] != args["wake_message"]
            || ["binding", "trigger", "dependencies"]
                .iter()
                .any(|key| result["rule"][key] != args["kind"][key])
        {
            return Err("registration receipt mismatch");
        }
        println!(
            "{} {} {}",
            args["request_key"], result["rule_ref"], result["status"]
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "wait_1234567890abcdef1234567890abcdef";
    fn row() -> Value {
        json!({"id":ID,"state":"waiting","owner":{"harness":"codex","sessionId":"a","hostId":"n"},"trigger":{"kind":"delay","delayMs":100},"scheduledAt":"2030-01-01T00:00:00Z","message":"inspect","dependencies":[],"completed":{}})
    }
    fn parse(v: Value) -> Option<Legacy> {
        active(&format!("{ID}.json"), v.to_string().as_bytes()).unwrap()
    }
    #[test]
    fn never_rearms_uncertain_or_terminal_rows() {
        for state in [
            "dispatching",
            "delivery_unknown",
            "resumed",
            "cancelled",
            "delivery_failed",
            "delivery_blocked",
        ] {
            let mut r = row();
            r["state"] = json!(state);
            assert!(parse(r).is_none())
        }
        let mut r = row();
        r["delivery"] = json!({"status":"ambiguous"});
        assert!(parse(r).is_none());
    }
    #[test]
    fn stable_absolute_time_and_exact_owner() {
        let mut r = row();
        r["humanRequestId"] = json!("q");
        r["expiresAt"] = r["scheduledAt"].clone();
        let w = parse(r.clone()).unwrap();
        let mut result = json!({"complete":true,"session_ref":"s","owner":{"harness":"codex","native_session_id":"a","node_ref":"n","instance_ref":"i"}});
        let session = resolved(&w.owner, &result).unwrap();
        result["owner"]["node_ref"] = json!("other");
        assert!(resolved(&w.owner, &result).is_err());
        let a = registration(w, session, vec![]).unwrap();
        assert_eq!(a["request_key"], format!("resume-after:{ID}"));
        assert_eq!(a["kind"]["trigger"]["at"], r["scheduledAt"]);
        assert_eq!(
            a["kind"]["binding"],
            json!({"human_request_id":"q","expires_at":r["expiresAt"]})
        );
        assert_eq!(a["wake_message"], "inspect");
    }
    #[test]
    fn preserves_turn_identity() {
        let mut r = row();
        r["scheduledAt"] = Value::Null;
        r["trigger"] = Value::Null;
        r["dependencies"] = json!([{"harness":"codex","sessionId":"b"}]);
        r["dependencyTurns"] = json!({"[\"codex\",\"b\"]":"turn"});
        let a = registration(parse(r).unwrap(), "s".into(), vec!["other".into()]).unwrap();
        assert_eq!(a["kind"]["binding"]["turns"]["other"], "turn");
    }
}
