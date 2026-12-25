//! Pure decisions of the chat action endpoints: request validation, the herder
//! request each action sends, and the answer shape the web UI reads. No I/O.
use axum::http::StatusCode;
use serde_json::{Value, json};

pub(super) const MAX_KEY: usize = 512;
pub(super) const MAX_HOST: usize = 255;
pub(super) const MAX_MODE: usize = 128;
const MAX_SAFE: u64 = (1 << 53) - 1;
const PERMISSION_MODES_EXEC: [&str; 4] = ["unset", "smart", "full", "off"];

/// A text field the server keeps as a host or a request key: non-empty, at
/// most `max` bytes, no control characters.
pub(super) fn bounded(field: &str, raw: &Value, max: usize) -> Result<String, String> {
    raw.as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= max && !s.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or_else(|| format!("{field} must be a non-empty string of at most {max} characters"))
}

/// The same check for a query parameter that may be absent.
pub(super) fn required(field: &str, raw: Option<&str>) -> Result<String, String> {
    raw.map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| format!("{field} is required"))
}

/// The optional host of a body: absent or null means "resolve by session id".
fn optional_host(body: &Value) -> Result<Option<String>, String> {
    match &body["hostId"] {
        Value::Null => Ok(None),
        raw => bounded("hostId", raw, MAX_HOST).map(Some),
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct Stop {
    pub host_id: Option<String>,
    pub input_id: String,
}

pub(super) fn parse_stop(body: &Value) -> Result<Stop, String> {
    Ok(Stop {
        host_id: optional_host(body)?,
        input_id: bounded("inputId", &body["inputId"], MAX_KEY)?,
    })
}

/// The herder stop request. The input id is the idempotency key, so a repeated
/// click addresses the same stop.
pub(super) fn stop_args(session_ref: &Value, input_id: &str) -> Value {
    json!({"session_ref": session_ref, "request_key": input_id})
}

/// The UI reads `held` and `nativeInterrupt` to tell a confirmed stop from an
/// unknown one. A receipt without a known interrupt state is reported as
/// needing reconciliation, never as success.
pub(super) fn stop_answer(receipt: &Value, input_id: &str, session_id: &str) -> Value {
    const KNOWN: [&str; 4] = [
        "acknowledged",
        "not_sent",
        "not_attempted_no_known_handoff",
        "required_or_reconcile",
    ];
    let native = receipt["native_interrupt"]
        .as_str()
        .filter(|state| KNOWN.contains(state))
        .unwrap_or("required_or_reconcile");
    let held = receipt["hold"] == "active";
    json!({
        "ok": native == "acknowledged" && held,
        "inputId": input_id,
        "sessionId": session_id,
        "held": held,
        "nativeInterrupt": native,
    })
}

pub(super) fn parse_model(body: &Value) -> Result<String, String> {
    body["model"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "model must be a non-empty string".to_owned())
}

/// Next-turn settings, the shape `session_set_settings` takes.
pub(super) fn settings_args(session_ref: &Value, settings: Value) -> Value {
    json!({"session_ref": session_ref, "settings": settings})
}

/// Confirmed only when the adapter reports back the model it now uses.
pub(super) fn model_answer(receipt: &Value, model: &str) -> Value {
    if receipt["observed"]["model"].as_str() == Some(model) {
        json!({"ok": true, "model": model, "appliesTo": "subsequent-turns"})
    } else {
        json!({"ok": false, "model": model, "error": "Среда не подтвердила модель; повтор не выполнен."})
    }
}

pub(super) fn parse_tier(body: &Value) -> Result<String, String> {
    match body["serviceTier"].as_str() {
        Some(tier @ ("normal" | "fast")) => Ok(tier.to_owned()),
        _ => Err("serviceTier must be normal or fast".to_owned()),
    }
}

pub(super) fn tier_settings(tier: &str) -> Value {
    json!({"serviceTier": tier})
}

pub(super) fn tier_answer(receipt: &Value, tier: &str) -> Value {
    let observed = receipt["observed"]["serviceTier"].as_str();
    if observed == Some(tier) {
        json!({"ok": true, "serviceTier": tier, "nativeServiceTier": tier, "appliesTo": "subsequent-turns"})
    } else {
        json!({
            "ok": false,
            "serviceTier": observed,
            "appliesTo": "subsequent-turns",
            "error": "Среда не подтвердила режим ответа. Обновите состояние перед следующим действием.",
        })
    }
}

/// The state the tier control reads. The current tier is shown only when the
/// session row carries one; the control stays settable either way.
pub(super) fn tier_state(row: &Value, session_id: &str) -> Value {
    let mut state = json!({
        "sessionId": session_id,
        "scope": "session",
        "canSet": true,
        "appliesTo": "subsequent-turns",
    });
    if let Some(tier @ ("normal" | "fast")) = row["serviceTier"].as_str() {
        state["serviceTier"] = json!(tier);
    }
    if let Some(native) = row["nativeServiceTier"].as_str() {
        state["nativeServiceTier"] = json!(native);
    }
    state
}

/// Unsupported, denied or malformed native readback stays unavailable.
pub(super) fn permission_state_unavailable(host_id: &str) -> Value {
    json!({
        "available": false,
        "hostId": host_id,
        "reason": "Нативное состояние разрешений для этой сессии недоступно; ответ не отправлен.",
    })
}

pub(super) fn permission_state_answer(
    host: &str, harness: &str, id: &str, result: Option<rmcp::model::CallToolResult>,
) -> Value {
    use herder::adapters::ahap_contract::{Target, readonly_permission::verify_summary};
    let target = Target { host_id:host.into(), harness:harness.into(), session_id:id.into() };
    let summary = result.filter(|value| value.is_error != Some(true))
        .and_then(|value| value.structured_content)
        .and_then(|value| verify_summary(value,&target));
    summary.map_or_else(|| permission_state_unavailable(host),
        |value| json!({"available":true,"hostId":host,"permissionState":value}))
}

/// Validates a permission-mode change. The change itself is not ported, so a
/// valid request is answered as not attempted.
pub(super) fn parse_mode_change(body: &Value) -> Result<(), String> {
    bounded("hostId", &body["hostId"], MAX_HOST)?;
    bounded("inputId", &body["inputId"], MAX_KEY)?;
    bounded("expectedCurrentMode", &body["expectedCurrentMode"], MAX_MODE)?;
    bounded("mode", &body["mode"], MAX_MODE)?;
    Ok(())
}

pub(super) fn mode_change_not_attempted() -> Value {
    json!({
        "ok": false,
        "state": "not_attempted",
        "error": "Смена режима разрешений ещё не перенесена на Rust-сервер; ничего не отправлено.",
    })
}

#[derive(Debug, PartialEq)]
pub(super) struct Respond {
    pub host_id: String,
    pub decision: &'static str,
}

pub(super) fn parse_respond(body: &Value) -> Result<Respond, String> {
    let host_id = bounded("hostId", &body["hostId"], MAX_HOST)?;
    let decision = match body["response"].as_str() {
        Some("allow") => "allow",
        Some("deny") => "deny",
        _ => return Err("response must be allow or deny".to_owned()),
    };
    if body["remember"].as_bool().unwrap_or(false) {
        return Err("remember is not supported for a native permission answer".to_owned());
    }
    Ok(Respond { host_id, decision })
}

/// The request key is derived from the request and decision, so a repeat of
/// the same answer is deduplicated by the owner rather than applied twice.
pub(super) fn respond_args(request_id: &str, decision: &str) -> Value {
    json!({
        "permission_ref": request_id,
        "decision": decision,
        "request_key": format!("permission:{request_id}:{decision}"),
    })
}

pub(super) fn respond_answer(decision: &str) -> Value {
    json!({"ok": true, "state": "accepted", "response": decision})
}

/// The answer for a write that failed. A request nothing handled, or a
/// definite refusal, is not attempted; an owner that could not confirm the
/// outcome is unknown and is never retried by the caller.
pub(super) fn write_failure(status: StatusCode, body: &Value) -> (StatusCode, Value) {
    if status == StatusCode::NOT_IMPLEMENTED {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({
                "ok": false,
                "state": "not_attempted",
                "error": "Эта операция ещё не перенесена на Rust-сервер; ничего не отправлено.",
            }),
        );
    }
    let code = body["error"].as_str().unwrap_or("operation_failed");
    if body["admissionUnknown"] == true {
        return (
            StatusCode::BAD_GATEWAY,
            json!({
                "ok": false,
                "state": "unknown",
                "error": "Исход не подтверждён; автоматического повтора нет.",
                "code": code,
            }),
        );
    }
    (
        StatusCode::CONFLICT,
        json!({"ok": false, "state": "not_attempted", "error": code, "code": code}),
    )
}

/// The label store is not ported. Reads and writes answer explicitly so the
/// panel shows that nothing was stored.
pub(super) fn label_unavailable() -> (StatusCode, Value) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"ok": false, "error": "Метаданные сессии ещё не перенесены на Rust-сервер; ничего не сохранено."}),
    )
}

pub(super) fn label_query(session_id: Option<&str>, harness: Option<&str>) -> Result<(String, String), String> {
    Ok((required("sessionId", session_id)?, required("harness", harness)?))
}

pub(super) fn queued_edit_check(body: &Value) -> Result<(), String> {
    if body["expectedMessage"].is_string() && body["message"].is_string() {
        Ok(())
    } else {
        Err("expectedMessage and message are required".to_owned())
    }
}

pub(super) fn queued_unavailable(input_id: &str) -> (StatusCode, Value) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        json!({
            "ok": false,
            "state": "not_attempted",
            "inputId": input_id,
            "error": "Очередь сообщений ещё не перенесена на Rust-сервер; изменение не отправлено.",
        }),
    )
}

#[derive(Debug, PartialEq)]
pub(super) struct QueueResume {
    pub host_id: String,
    pub input_id: String,
    pub expected_revision: u64,
}

pub(super) fn parse_queue_resume(body: &Value) -> Result<QueueResume, String> {
    let revision = body["expectedRevision"]
        .as_u64()
        .filter(|n| *n <= MAX_SAFE)
        .ok_or_else(|| "expectedRevision must be a safe non-negative integer".to_owned())?;
    Ok(QueueResume {
        host_id: bounded("hostId", &body["hostId"], MAX_KEY)?,
        input_id: bounded("inputId", &body["inputId"], MAX_KEY)?,
        expected_revision: revision,
    })
}

pub(super) fn queue_get_args(host_id: &str, session_id: &str) -> Value {
    json!({"hostId": host_id, "harness": "zcode", "sessionId": session_id})
}

pub(super) fn queue_resume_args(request: &QueueResume, session_id: &str) -> Value {
    json!({
        "hostId": request.host_id,
        "harness": "zcode",
        "sessionId": session_id,
        "inputId": request.input_id,
        "expectedRevision": request.expected_revision,
    })
}

/// The native readback is not a job and must not be invented from an acknowledgement alone.
fn queue_native_state(state: &Value) -> bool {
    let safe = |v: &Value| v.as_u64().is_some_and(|n| n <= MAX_SAFE);
    state["autoDrain"].is_boolean() && safe(&state["baseRevision"]) && safe(&state["pendingCount"])
        && state["loaded"] == true && state["capability"] == "setAutoDrain"
        && state["nativeState"].as_str().is_some_and(|s| !s.is_empty())
        && (state["oldestQueueItemId"].is_null() || state["oldestQueueItemId"].is_string())
}

/// The owner replies synchronously: `outcome` is the final decision, `nativeState` its exact readback.
/// Treat missing, foreign or inconsistent evidence as unknown, and never manufacture a pollable job.
pub(super) fn queue_resume_answer(core: &Value, request: &QueueResume, session_id: &str) -> (StatusCode, Value) {
    let target = queue_get_args(&request.host_id, session_id);
    let answer = |state: &str, outcome: Option<&str>, readback: Option<&Value>, error: &str| {
        let mut body = json!({"target":target,"inputId":request.input_id,"state":state,
            "nonRetryable":state != "not_attempted","error":error});
        if let Some(outcome) = outcome { body["outcome"] = json!(outcome); }
        if let Some(readback) = readback { body["nativeState"] = readback.clone(); }
        (StatusCode::OK, body)
    };
    let unknown = || answer("unknown", None, None, "Исход команды неизвестен; повтор не выполняется.");
    // Absence is allowed only on documented legacy fields; a present malformed or conflicting
    // flag is not proof of no write and must not release the caller's durable input intent.
    let flag = |key: &str| match core.get(key) { None => Some(None), Some(v) => v.as_bool().map(Some) };
    let Some(non_retryable) = flag("nonRetryable") else { return unknown(); };
    let Some(ok) = flag("ok") else { return unknown(); };
    let outcome = core["outcome"].as_str();
    let status = core["status"].as_str();
    if core["target"] != target || core["inputId"] != request.input_id || core["state"] == "unknown"
        || non_retryable == Some(true)
        || (core.get("outcome").is_some() && outcome.is_none()) || (core.get("status").is_some() && status.is_none())
        || (outcome.is_some() && status.is_some() && outcome != status) { return unknown(); }
    let (outcome, readback) = if let Some(outcome) = outcome {
        let accepted = outcome == "accepted";
        let expected_state = if accepted { "queued" } else { "not_attempted" };
        if core["state"] != expected_state || (accepted && ok == Some(false))
            || (!accepted && (non_retryable != Some(false) || ok == Some(true))) { return unknown(); }
        (outcome, &core["nativeState"])
    } else if let Some(status) = status {
        // Legacy no-write needs an explicit failed operation; accepted needs its exact readback.
        if (!core["state"].is_object() && !core["state"].is_null() && core["state"] != "not_attempted")
            || (status == "accepted" && ok == Some(false)) || (status != "accepted" && ok != Some(false)) { return unknown(); }
        (status, &core["state"])
    } else if core["state"] == "not_attempted" && non_retryable == Some(false) && ok != Some(true) {
        ("not-submitted", &Value::Null)
    } else { return unknown(); };
    let readback = queue_native_state(readback).then_some(readback);
    match outcome {
        "accepted" if readback.is_some_and(|s| s["autoDrain"] == true && s["baseRevision"].as_u64().is_some_and(|r| r >= request.expected_revision)) => answer(
            "accepted", Some(outcome), readback, "Команда принята владельцем очереди. Запуск сообщения не подтверждён; повтор не выполняется.",
        ),
        "stale-no-write" => answer("not_attempted", Some(outcome), readback, "Состояние очереди изменилось; обновите очередь перед новым действием."),
        "not-submitted" => answer("not_attempted", Some(outcome), readback, "Native-команда не была отправлена."),
        _ => unknown(),
    }
}

pub(super) fn parse_exec_put(body: &Value) -> Result<(), String> {
    bounded("hostId", &body["hostId"], MAX_HOST)?;
    body["expectedRevision"]
        .as_u64()
        .filter(|n| *n <= MAX_SAFE)
        .ok_or_else(|| "expectedRevision must be a safe non-negative integer".to_owned())?;
    match body["mode"].as_str() {
        Some(mode) if PERMISSION_MODES_EXEC.contains(&mode) => Ok(()),
        _ => Err("mode must be unset, smart, full or off".to_owned()),
    }
}

/// The MiniMax execution policy is not ported. Both the read and the write
/// say so; a write is never reported as configured.
pub(super) fn exec_policy_unavailable() -> (StatusCode, Value) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        json!({
            "available": false,
            "state": "not_attempted",
            "error": "Политика запусков MiniMax ещё не перенесена на Rust-сервер; ничего не сохранено.",
        }),
    )
}

#[cfg(test)]
mod tests;
