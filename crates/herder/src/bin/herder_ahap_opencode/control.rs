use super::*;
use reqwest::Method;
use std::time::Duration;

pub(super) fn prompt(opts: Value) -> Reply {
    if opts.get("attachments").is_some() || opts["origin"] == "automation" {
        return Err(BAD);
    }
    let o: wire::SendMessageOptions = serde_json::from_value(opts).map_err(|_| BAD)?;
    // v2 has no expected-turn CAS. Never downgrade a guarded steer to an ordinary prompt.
    if o.start == Some(true)
        || o.active_turn_only == Some(true)
        || o.expected_turn_id.is_some()
        || o.retained_inbox_ids.is_some()
        || o.recovery_boundary.is_some()
        || o.expected_task_binding.is_some()
        || o.automation_purpose.is_some()
        || o.images.as_ref().is_some_and(|v| !v.is_empty())
        || o.message.trim().is_empty()
        || (o.queue == Some(true) && o.steer == Some(true))
    {
        return Err(BAD);
    }
    let delivery = if o.queue == Some(true) { "queue" } else { "steer" };
    let mut body = json!({"text":o.message,"delivery":delivery});
    if let Some(key) = &o.input_id {
        body["metadata"] = json!({"agentHerderInputId":key});
    }
    Ok(body)
}

pub(super) fn automatic(opts: &Value) -> Result<(&str, &str), Fault> {
    if opts["origin"] != "automation" || opts["queue"] != true || opts["steer"] == true {
        return Err(BAD);
    }
    let mut checked = opts.clone();
    checked.as_object_mut().ok_or(BAD)?.remove("origin");
    prompt(checked)?;
    Ok((opts["inputId"].as_str().ok_or(BAD)?, opts["message"].as_str().ok_or(BAD)?))
}

pub(super) async fn continue_turn(peer: &OpenCodeConnection, addr: &SessionAddress, opts: &Value) -> Reply {
    use herder::adapters::opencode::control::OpenCodeSessionControl;
    use herder::domain::adapter::{DispatchPlan, RequestKey, SendMode, SubmitError};
    let (key, text) = automatic(opts)?;
    let plan = DispatchPlan { target: addr.clone(), mode: SendMode::Queue, expected_turn: None };
    let result = OpenCodeSessionControl::new(peer.clone())
        .submit_automatic_continuation(plan, text, &RequestKey(key.into())).await;
    let mut out = json!({"sessionId":addr.native_session_id,"inputId":key,"ok":false});
    match result {
        Ok(admission) => {
            out["ok"] = json!(true);
            out["admitted"] = json!(true);
            out["nativeInputMessageId"] = json!(admission.receipt.native_id);
        }
        Err(SubmitError::DefinitelyNotSent { .. }) => out["notSubmitted"] = json!(true),
        Err(_) => out["admissionUnknown"] = json!(true),
    }
    Ok(out)
}

fn message_id(s: &str) -> bool {
    s.strip_prefix("msg_").is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric()))
}

#[test]
fn only_unguarded_prompt_modes_are_native() {
    let body = prompt(json!({"message":"m","queue":true,"inputId":"k"})).unwrap();
    assert_eq!(body, json!({"text":"m","delivery":"queue","metadata":{"agentHerderInputId":"k"}}));
    assert_eq!(prompt(json!({"message":"m","steer":true})).unwrap()["delivery"], "steer");
    for key in ["activeTurnOnly", "start", "attachments"] {
        assert!(prompt(json!({"message":"m",(key):true})).is_err());
    }
    assert!(prompt(json!({"message":"m","queue":true,"steer":true})).is_err());
}

#[test]
fn reconcile_only_unique_exacts() {
    assert!(message_id("msg_abc1"));
    for id in ["msg_", "msg_../", "ses_a"] {
        assert!(!message_id(id));
    }
    let row = json!({"info":{"role":"user","sessionID":"ses_a","id":"msg_x","metadata":{"agentHerderInputId":"key"}}});
    let check = |rows: &[Value]| lookup("ses_a", "key", rows);
    assert_eq!(check(&[row.clone()])["receipt"]["nativeInputMessageId"], "msg_x");
    assert_eq!(check(&[])["state"], "unknown");
    assert_eq!(check(&[row.clone(), row.clone()])["state"], "unknown");
    assert_eq!(lookup("ses_b", "key", &[row])["state"], "unknown");
}

pub(super) fn lookup(id: &str, key: &str, rows: &[Value]) -> Value {
    let unknown = json!({"state":"unknown"});
    let mut found = None;
    for r in rows {
        let info = &r["info"];
        let keys = [
            &r["metadata"]["agentHerderInputId"],
            &info["metadata"]["agentHerderInputId"],
            &r["inputId"],
            &info["inputId"],
        ];
        if !keys.iter().any(|v| **v == key) {
            continue;
        }
        let role = r.get("type").or(r.get("role")).unwrap_or(&info["role"]);
        if role != "user" {
            continue;
        }
        let mid = r.get("id").unwrap_or(&info["id"]);
        if found.is_some()
            || !scoped(r, id)
            || info.get("sessionId").is_some_and(|s| s != id)
            || keys.iter().any(|v| !v.is_null() && **v != key)
            || info.get("id").is_some_and(|v| v != mid)
            || !mid.as_str().is_some_and(message_id)
        {
            return unknown;
        }
        found = Some(mid);
    }
    // A bounded history miss cannot prove refusal.
    match found {
        None => unknown,
        Some(mid) => json!({"state":"admitted","receipt":{"ok":true,"admission":"accepted",
            "admitted":true,"sessionId":id,"inputId":key,"nativeInputMessageId":mid}}),
    }
}

pub(super) fn admission(id: &str, mode: &str, key: Option<&str>, status: u16, body: &Value) -> Value {
    let r = body.get("data").unwrap_or(body);
    let success = (200..300).contains(&status);
    let mut out = json!({"ok":false,"sessionId":id});
    if let Some(k) = key {
        out["inputId"] = json!(k);
    }
    let exact = scoped(r, id) && scoped(body, id)
        && r.get("delivery").is_none_or(|v| v == mode)
        && r.get("inputId").is_none_or(|v| v.as_str() == key)
        && r["metadata"].get("agentHerderInputId").is_none_or(|v| v.as_str() == key);
    let mid = r.get("nativeInputMessageId").or_else(|| if success { r.get("id") } else { None });
    let pending = r["pending"] == true || r["admission"] == "pending";
    let accepted = pending
        || r["admitted"] == true
        || r["admission"] == "accepted"
        || r["turnId"].as_str().is_some_and(valid)
        || mid.is_some();
    if exact && (accepted || (success && r.is_object() && r["admissionUnknown"] != true && r["admission"] != "unknown"))
        && mid.is_none_or(|m| m.as_str().is_some_and(message_id)) {
        out["ok"] = json!(success);
        out["admitted"] = json!(true);
        out["admission"] = json!(if pending { "pending" } else { "accepted" });
        if pending {
            out["pending"] = json!(true);
        }
        if let Some(m) = mid {
            out["nativeInputMessageId"] = m.clone();
        }
        if r["turnId"].as_str().is_some_and(valid) {
            out["turnId"] = r["turnId"].clone();
        }
    } else if exact
        && !accepted
        && !success
        && r["admissionUnknown"] != true
        && r["admission"] != "unknown"
        && (r["notSubmitted"] == true || r["admission"] == "not_submitted")
    {
        out["notSubmitted"] = json!(true);
        out["admission"] = json!("not_submitted");
        let error = r.get("error").filter(|e| e.is_object()).unwrap_or(r);
        let code = error["code"].as_str().unwrap_or_default().to_ascii_lowercase().replace('-', "_");
        if status < 500
            && !matches!(status, 401 | 403)
            && matches!(
                code.as_str(),
                "quota_exhausted"
                    | "quota_exceeded"
                    | "insufficient_quota"
                    | "usage_limit_exceeded"
                    | "usage_limit_exhausted"
            )
        {
            out["quotaFailure"] = json!({"classification":"quota_exhausted"});
        }
    } else {
        out["admission"] = json!("unknown");
        out["admissionUnknown"] = json!(true);
        out["nonRetryable"] = json!(true);
        out["error"] = json!("Prompt outcome unknown; reconcile before continuing");
    }
    out
}

pub(super) async fn stop(peer: &OpenCodeConnection, id: &str) -> Value {
    let path = format!("/api/session/{id}/interrupt?resume=false");
    let ok = match peer.request("stop", Method::POST, &path) {
        Ok(req) => req.send().await.is_ok_and(|r| r.status().is_success()),
        Err(_) => false,
    };
    if ok {
        json!({"ok":true,"nativeInterrupt":"acknowledged"})
    } else {
        json!({"ok":false,"nativeInterrupt":"required_or_reconcile","nonRetryable":true,"error":"Interrupt unconfirmed"})
    }
}

pub(super) async fn send(peer: &OpenCodeConnection, addr: &SessionAddress, body: Value) -> Reply {
    let id = &addr.native_session_id;
    let req = peer.request("prompt", Method::POST, &format!("/api/session/{id}/prompt")).map_err(|_| BAD)?;
    let result = tokio::time::timeout(Duration::from_secs(15), async {
        match req.json(&peer.api().prompt_body(&body)).send().await {
            Ok(r) => (r.status().as_u16(), r.json().await.unwrap_or(Value::Null)),
            Err(_) => (0, Value::Null),
        }
    })
    .await;
    let timed_out = result.is_err();
    let (status, raw) = result.unwrap_or_default();
    let key = body["metadata"]["agentHerderInputId"].as_str();
    let mut out = admission(id, body["delivery"].as_str().unwrap(), key, status, &raw);
    if timed_out {
        out["nativeInterrupt"] = stop(peer, id).await["nativeInterrupt"].clone();
    } else if out["ok"] == true
        && let Some(mid) = out["nativeInputMessageId"].as_str()
    {
        let _ = tokio::time::timeout(Duration::from_secs(3), wake(peer, addr, mid)).await;
    }
    Ok(out)
}

async fn wake(peer: &OpenCodeConnection, addr: &SessionAddress, mid: &str) {
    let id = &addr.native_session_id;
    if let Ok(s) = OpenCodeSessionReader::new(peer.clone()).get_session(addr, "wake").await
        && s.time.is_busy() == Some(false)
        && s.needs_permission != Some(true)
        && let Ok(wake) = peer.request("wake", Method::PATCH, &format!("/api/session/{id}/inbox/{mid}"))
    {
        // Change only the admitted inbox item; never replay the prompt.
        let _ = wake.json(&json!({"delivery":"steer"})).send().await;
    }
}
