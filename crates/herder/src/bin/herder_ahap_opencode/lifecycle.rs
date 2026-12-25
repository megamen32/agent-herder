use super::*;
use reqwest::Method;
use std::collections::HashSet;

fn data(v: &Value) -> &Value {
    v.get("data").unwrap_or(v)
}

fn sid(v: &Value) -> Result<&str, Fault> {
    v.as_str().filter(|s| s.starts_with("ses") && valid(s)).ok_or(FAILED)
}

fn related(root: &Value, child: &Value) -> bool {
    sid(&root["id"]).is_ok()
        && sid(&child["id"]).is_ok()
        && root["id"] != child["id"]
        && child["parentID"] == root["id"]
        && ["/projectID", "/location/directory"].iter().all(|key| {
            root.pointer(key)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
                && root.pointer(key) == child.pointer(key)
        })
}

fn exact(raw: &Value, id: &str) -> Reply {
    let row = data(raw);
    if row["id"] != id {
        return Err(FAILED);
    }
    Ok(row.clone())
}

async fn read(peer: &OpenCodeConnection, id: &str) -> Reply {
    exact(&get(peer, &format!("/api/session/{id}")).await?, id)
}

fn children<'a>(root: &Value, raw: &'a Value) -> Result<Vec<&'a str>, Fault> {
    let rows = data(raw).as_array().ok_or(FAILED)?;
    if rows.len() > 100 || raw.pointer("/cursor/next").is_some_and(|v| !v.is_null()) {
        return Err(FAILED);
    }
    let mut seen = HashSet::new();
    rows.iter()
        .map(|row| {
            let id = sid(&row["id"])?;
            if !related(root, row) || !seen.insert(id) {
                return Err(FAILED);
            }
            Ok(id)
        })
        .collect()
}

async fn relative(peer: &OpenCodeConnection, base: &Value, id: &str, parent: bool) -> Reply {
    let addr = SessionAddress {
        instance: peer.instance().clone(),
        native_session_id: id.into(),
    };
    let s = OpenCodeSessionReader::new(peer.clone())
        .get_session(&addr, "tree")
        .await
        .map_err(|_| FAILED)?;
    let other =
        json!({"id":id,"parentID":s.parent_session_id,"projectID":s.project_id,"location":{"directory":s.directory}});
    let (root, child) = if parent { (&other, base) } else { (base, &other) };
    if !related(root, child) {
        return Err(FAILED);
    }
    session(s)
}

fn permission_supported(status: u16) -> Result<bool, Fault> {
    match status { 200 => Ok(true), 404 => Ok(false), _ => Err(FAILED) }
}

fn requests(raw: &Value, id: &str) -> Result<Vec<Value>, Fault> {
    let mut seen = HashSet::new();
    data(raw)
        .as_array()
        .ok_or(FAILED)?
        .iter()
        .map(|r| {
            let key = r["id"].as_str().filter(|v| valid(v)).ok_or(FAILED)?;
            if r["sessionID"] != id || !seen.insert(key) {
                return Err(FAILED);
            }
            let mut item =
                json!({"id":key,"canRespond":true,"nativeMethod":"POST /api/session/:id/permission/:requestId/reply"});
            for (src, dst) in [("action", "toolName"), ("message", "reason")] {
                if let Some(s) = r[src].as_str() {
                    item[dst] = json!(s);
                }
            }
            if let Some(a) = r["resources"].as_array().filter(|a| !a.is_empty()) {
                let parts = a.iter().map(Value::as_str).collect::<Option<Vec<_>>>().ok_or(FAILED)?;
                item["command"] = json!(parts.join(", "));
            }
            Ok(item)
        })
        .collect()
}

fn state(row: &Value, host: &str, pending: Vec<Value>, now: String) -> Reply {
    let mut out = json!({"target":{"hostId":host,"harness":"opencode","sessionId":row["id"]},
        "scope":"session","supportedModes":["default","plan","fullAuto"],"canSetMode":true,
        "pendingRequests":pending,"observedAt":now});
    if let Some(rules) = row.get("permissions") {
        for rule in rules.as_array().ok_or(FAILED)? {
            if rule["action"] == "*" && rule["resource"] == "*" {
                out["currentMode"] = match rule["effect"].as_str() {
                    Some("allow") => json!("fullAuto"),
                    Some("ask" | "deny") => rule["effect"].clone(),
                    _ => return Err(FAILED),
                };
                break;
            }
        }
    }
    Ok(out)
}

fn patch(method: &str, opts: Value) -> Reply {
    if method == "renameSession" {
        let o: wire::RenameOptions = serde_json::from_value(opts).map_err(|_| BAD)?;
        if o.title.trim().is_empty() {
            return Err(BAD);
        }
        return Ok(json!({"title":o.title.trim()}));
    }
    let o: wire::SetPermissionsOptions = serde_json::from_value(opts).map_err(|_| BAD)?;
    let mut rules = vec![];
    for tool in o
        .allowed_tools
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if tool.contains('*') {
            return Err(BAD);
        }
        rules.push(json!({"action":tool,"resource":"*","effect":"allow"}));
    }
    if let Some(mode) = o.mode {
        let effect = match mode.as_str() {
            "plan" | "default" => "ask",
            "fullAuto" => "allow",
            _ => return Err(BAD),
        };
        rules.push(json!({"action":"*","resource":"*","effect":effect}));
    }
    if rules.is_empty() {
        return Err(BAD);
    }
    Ok(json!({"permissions":rules}))
}

fn decision(p: &wire::Params, pending: &[Value]) -> Result<(String, Value), Fault> {
    let key = p.permission_id.as_deref().filter(|s| valid(s)).ok_or(BAD)?;
    if !pending.iter().any(|r| r["id"] == key) {
        return Err(FAILED);
    }
    let choice = match p.response.ok_or(BAD)? {
        wire::PermissionResponse::Deny => "reject",
        wire::PermissionResponse::Allow if p.remember == Some(true) => "always",
        _ => "once",
    };
    Ok((format!("permission/{key}/reply"), json!({"decision":choice})))
}

fn outcome(id: &str, ok: bool) -> Value {
    if ok {
        json!({"ok":true,"sessionId":id})
    } else {
        json!({"ok":false,"sessionId":id,"nonRetryable":true,"error":"Unconfirmed operation; reconcile before continuing"})
    }
}

fn confirmed(before: &Value, body: &Value, after: Option<&Value>) -> Value {
    let id = before["id"].as_str().unwrap();
    let ok = after.is_some_and(|a| a["id"] == id && body.as_object().unwrap().iter().all(|(k, v)| a[k] == *v));
    let mut out = outcome(id, ok);
    if ok && body.get("title").is_some() {
        out["title"] = body["title"].clone();
        out["previousTitle"] = before["title"].clone();
    }
    out
}

async fn write(peer: &OpenCodeConnection, method: Method, path: &str, body: Option<&Value>) -> Reply {
    let req = peer.request("lifecycle", method, path).map_err(|_| BAD)?;
    let req = if let Some(b) = body { req.json(b) } else { req };
    let response = req.send().await.map_err(|_| FAILED)?;
    if !response.status().is_success() {
        return Err(FAILED);
    }
    if path.ends_with("/fork") {
        return response.json().await.map_err(|_| FAILED);
    }
    Ok(Value::Null)
}

fn idle(row: &Value, active: &Value, queues: &[Value], root: Option<&Value>) -> bool {
    let Some(id) = row["id"].as_str() else { return false };
    let t = &row["time"];
    root.is_none_or(|r| related(r, row))
        && t.is_object()
        && t["archived"].is_null()
        && matches!(row["needsPermission"], Value::Null | Value::Bool(false))
        && (t["busy"].is_null() || matches!((t["busy"].as_f64(),t["idle"].as_f64()),(Some(b),Some(i)) if i>=b))
        && data(active).as_object().is_some_and(|m| !m.contains_key(id))
        && queues.iter().all(|q| data(q).as_array().is_some_and(Vec::is_empty))
}

async fn ready(peer: &OpenCodeConnection, id: &str, root: Option<&Value>) -> Result<bool, Fault> {
    let path = format!("/api/session/{id}");
    let mut queues = vec![];
    for name in ["permission", "form", "inbox"] {
        queues.push(get(peer, &format!("{path}/{name}")).await?);
    }
    let active = get(peer, "/api/session/active").await?;
    Ok(idle(&read(peer, id).await?, &active, &queues, root))
}

pub(super) async fn run(peer: &OpenCodeConnection, c: &Call, id: &str) -> Reply {
    let method = c.method();
    let p = &c.params;
    let path = format!("/api/session/{id}");
    let row = read(peer, id).await?;
    match method {
        "getParent" => match &row["parentID"] {
            Value::Null => Ok(Value::Null),
            v => relative(peer, &row, sid(v)?, true).await,
        },
        "listChildren" => {
            let raw = get(peer, &format!("/api/session?parentID={id}&order=asc")).await?;
            let mut rows = vec![];
            for child in children(&row, &raw)? {
                rows.push(relative(peer, &row, child, false).await?);
            }
            Ok(Value::Array(rows))
        }
        "getPermissionState" | "respondPermission" => {
            let response = peer.request("permissions", Method::GET, &format!("{path}/permission"))
                .map_err(|_| FAILED)?.send().await.map_err(|_| FAILED)?;
            let supported = permission_supported(response.status().as_u16())?;
            if method == "getPermissionState" && !supported {
                // A missing native permission endpoint supplies no evidence of zero pending requests.
                return Ok(Value::Null);
            }
            let raw = if supported { response.json().await.map_err(|_| FAILED)? }
                else { json!([]) };
            let pending = requests(&raw, id)?;
            if method == "getPermissionState" {
                return state(&row, &peer.instance().node.0, pending, chrono::Utc::now().to_rfc3339());
            }
            let (suffix, body) = decision(p, &pending)?;
            Ok(outcome(
                id,
                write(peer, Method::POST, &format!("{path}/{suffix}"), Some(&body))
                    .await
                    .is_ok(),
            ))
        }
        "renameSession" | "setPermissions" => {
            let body = patch(method, p.options.clone().ok_or(BAD)?)?;
            // Even a lost PATCH response can be reconciled by exact readback.
            let _ = write(peer, Method::PATCH, &path, Some(&body)).await;
            Ok(confirmed(&row, &body, read(peer, id).await.ok().as_ref()))
        }
        "recover" | "forkSession" => {
            let prompt = p
                .message
                .as_ref()
                .map(|m| control::prompt(json!({"message":m,"queue":true})))
                .transpose()?;
            let target = if method == "forkSession" {
                let Ok(raw) = write(peer, Method::POST, &format!("{path}/fork"), Some(&json!({}))).await else {
                    return Ok(outcome(id, false));
                };
                let child = data(&raw);
                if !related(&row, child) {
                    return Ok(outcome(id, false));
                }
                let child_id = sid(&child["id"])?;
                if relative(peer, &row, child_id, false).await.is_err() {
                    return Ok(outcome(id, false));
                }
                child_id.to_owned()
            } else {
                if write(
                    peer,
                    Method::POST,
                    &format!("/api/experimental/session/{id}/wait"),
                    None,
                )
                .await
                .is_err()
                {
                    return Ok(outcome(id, false));
                }
                id.to_owned()
            };
            if prompt.is_none() && method == "forkSession" {
                return Ok(outcome(&target, true));
            }
            if !ready(peer, &target, (method == "forkSession").then_some(&row))
                .await
                .unwrap_or(false)
            {
                return Ok(outcome(&target, false));
            }
            let Some(body) = prompt else { return Ok(outcome(&target, true)); };
            let addr = SessionAddress {
                instance: peer.instance().clone(),
                native_session_id: target.clone(),
            };
            let mut out = control::send(peer, &addr, body)
                .await
                .unwrap_or_else(|_| outcome(&target, false));
            if method == "forkSession" {
                out["nonRetryable"] = json!(true);
            }
            Ok(out)
        }
        _ => Err(BAD),
    }
}
#[cfg(test)]
#[path = "lifecycle_tests.rs"]
mod tests;
