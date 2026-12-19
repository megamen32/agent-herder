//! Pure decisions of the limit-handoff recipe (`workflows/limit-handoff.json`).
//!
//! Workflow guests cannot call native code, so the recipe carries the same rules in its
//! `pureDecisions` helpers. This module is the reference for those rules: data in, decision out.
//! Relay calls, clock reads and state writes stay in the recipe's edges. The e2e tests in
//! `e2e_tests.rs` run the recipe against a fake relay and check it against these constants.
#![allow(dead_code)] // The guest carries these rules; this module is their reference and test oracle.

use serde_json::{Value, json};

pub const WINDOW_MS: u64 = 900_000;
pub const STEP_MS: u64 = 30_000;
pub const RETRY_BASE_MS: u64 = 30_000;
pub const RETRY_CAP_MS: u64 = 300_000;
pub const MAX_ESCALATION_ATTEMPTS: u32 = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Carried {
    Fresh,
    Drain,
    Finished,
}

/// Decides what a persisted escalation means for this run. `status` is the stored `status` field.
pub fn carried_escalation(status: Option<&str>) -> Carried {
    match status {
        Some("done") => Carried::Finished,
        Some("pending") => Carried::Drain,
        _ => Carried::Fresh,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayErrorClass {
    /// The relay did not settle the call: unavailable, or a deadline. The same keyed call is retried.
    Unavailable,
    /// The owner holds STOP: no request is created and no fallback is attempted.
    Held,
    /// The outcome is unknown and must not be repeated: a person confirms it.
    Manual,
    Other,
}

/// Relay error codes that mean "outcome not settled, retry the same keyed call".
/// `gptadmin_deadline` is the relay's per-call deadline; `owner_read_timeout` is the owner read timeout.
/// `gptadmin_create_pending` is an admitted create that is still starting: repeat the same key.
/// `gptadmin_create_not_sent` is a create that certainly sent nothing (effect none): repeat the same key.
pub const UNSETTLED_RELAY_CODES: [&str; 5] = [
    "gptadmin_unavailable",
    "gptadmin_deadline",
    "owner_read_timeout",
    "gptadmin_create_pending",
    "gptadmin_create_not_sent",
];

/// Relay error codes that mean "the outcome is unknown and retry is forbidden": a person must confirm.
pub const MANUAL_RELAY_CODES: [&str; 1] = ["gptadmin_outcome_unknown"];

/// Classifies a relay error text. Matches by containment, like the recipe's `includes`.
pub fn classify_relay_error(text: &str) -> RelayErrorClass {
    if text.contains("human_stop_held") {
        RelayErrorClass::Held
    } else if MANUAL_RELAY_CODES.iter().any(|code| text.contains(code)) {
        RelayErrorClass::Manual
    } else if UNSETTLED_RELAY_CODES.iter().any(|code| text.contains(code)) {
        RelayErrorClass::Unavailable
    } else {
        RelayErrorClass::Other
    }
}

/// Maps a `session_create` error text to a reply. Only unsettled outcomes are retried.
pub fn create_error_reply(text: &str) -> CreateReply {
    match classify_relay_error(text) {
        RelayErrorClass::Unavailable => CreateReply::Unavailable,
        RelayErrorClass::Manual => CreateReply::Unknown,
        RelayErrorClass::Held | RelayErrorClass::Other => CreateReply::Failed(text.to_owned()),
    }
}

/// Maps a `human_request_create` error text to a reply.
pub fn escalation_error_reply(text: &str) -> EscalationReply {
    match classify_relay_error(text) {
        RelayErrorClass::Unavailable => EscalationReply::Unavailable,
        RelayErrorClass::Held => EscalationReply::Held,
        RelayErrorClass::Manual | RelayErrorClass::Other => EscalationReply::Rejected,
    }
}

/// Deadline of the create phase, fixed at the first queued or unavailable reply.
pub fn create_deadline(reset_at_ms: u64, current_ms: u64) -> u64 {
    effective_reset(reset_at_ms, current_ms) + WINDOW_MS
}

/// The relay's answer to `session_create`, already classified by the edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateReply {
    /// `effect == "pending"`: the create is queued under its key.
    Queued,
    /// The relay answered an unsettled code (`gptadmin_unavailable`, `gptadmin_deadline`, `gptadmin_create_pending`).
    Unavailable,
    /// The relay answered `gptadmin_outcome_unknown`: the create may exist and must not be repeated.
    Unknown,
    /// Any other relay error. The recipe rethrows it.
    Failed(String),
    /// A settled receipt. `confirmed` is `create.effect == "confirmed"`; `top_unknown` is `effect == "unknown"`.
    Receipt {
        child: Option<String>,
        confirmed: bool,
        top_unknown: bool,
    },
}

/// Why the create phase escalates: the deadline passed, or the outcome is unknown and needs a person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Escalation {
    Deadline,
    ManualConfirm,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateStep {
    Admitted(String),
    Wait(u64),
    Escalate(Escalation),
    Warn(&'static str),
    Fail,
}

/// `unsettled` counts the consecutive create replies that did not settle the call (including this one).
pub fn create_step(reply: &CreateReply, current_ms: u64, deadline_ms: u64, unsettled: u32) -> CreateStep {
    match reply {
        CreateReply::Failed(_) => CreateStep::Fail,
        CreateReply::Receipt {
            child: Some(child),
            confirmed: true,
            top_unknown: false,
        } => CreateStep::Admitted(child.clone()),
        CreateReply::Receipt { .. } => {
            CreateStep::Warn("warning: reconcile create receipt before resuming")
        }
        CreateReply::Unknown => CreateStep::Escalate(Escalation::ManualConfirm),
        CreateReply::Queued | CreateReply::Unavailable if current_ms >= deadline_ms => {
            CreateStep::Escalate(Escalation::Deadline)
        }
        CreateReply::Queued => CreateStep::Wait(STEP_MS.min(deadline_ms - current_ms)),
        CreateReply::Unavailable => {
            CreateStep::Wait(create_retry_delay(unsettled).min(deadline_ms - current_ms))
        }
    }
}

/// Wait before retrying an unsettled relay call: 30s doubling per consecutive attempt, capped at 300s.
/// Attempts 0 and 1 both wait the first step.
pub fn create_retry_delay(attempt: u32) -> u64 {
    let doublings = attempt.saturating_sub(1).min(16);
    (RETRY_BASE_MS << doublings).min(RETRY_CAP_MS)
}

/// The reset instant used for callbacks: the event's reset, or child admission when unknown.
pub fn effective_reset(reset_at_ms: u64, admitted_ms: u64) -> u64 {
    if reset_at_ms == 0 {
        admitted_ms
    } else {
        reset_at_ms
    }
}

/// How long to wait after admission before the first callback poll. Zero means no wait.
pub fn reset_wait(reset_at_ms: u64, admitted_ms: u64) -> u64 {
    let reset = effective_reset(reset_at_ms, admitted_ms);
    reset.saturating_sub(admitted_ms)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallbackStep {
    Delivered,
    Wait(u64),
    Escalate,
}

/// `acked` is true only for an exact child/parent `acked` receipt. A failed status read is not acked.
/// `unreadable` counts the consecutive failed status reads (including the latest); zero means a readable, unacked poll.
pub fn callback_step(acked: bool, current_ms: u64, reset_ms: u64, unreadable: u32) -> CallbackStep {
    if acked {
        return CallbackStep::Delivered;
    }
    let left = (reset_ms + WINDOW_MS).saturating_sub(current_ms);
    if left == 0 {
        CallbackStep::Escalate
    } else {
        let wait = if unreadable == 0 { STEP_MS } else { create_retry_delay(unreadable) };
        CallbackStep::Wait(wait.min(left))
    }
}

/// The relay's answer to `human_request_create`, classified by the edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EscalationReply {
    Created(String),
    /// Relay accepted the call but returned no request ID.
    Malformed,
    /// STOP is held: no request is created and no fallback is attempted.
    Held,
    Unavailable,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EscalationStep {
    Done(String),
    Wait(u64),
    Stop(&'static str),
}

/// `attempt` starts at 1. A persisted escalation stays pending until `Done`.
pub fn escalation_step(reply: &EscalationReply, attempt: u32) -> EscalationStep {
    match reply {
        EscalationReply::Created(id) => EscalationStep::Done(id.clone()),
        EscalationReply::Unavailable if attempt >= MAX_ESCALATION_ATTEMPTS => EscalationStep::Stop(
            "warning: escalation persisted; reconcile on the next recovery",
        ),
        EscalationReply::Unavailable => EscalationStep::Wait(STEP_MS),
        EscalationReply::Held => EscalationStep::Stop(
            "warning: human stop held; escalation persisted without a fallback request",
        ),
        EscalationReply::Rejected => {
            EscalationStep::Stop("warning: human request rejected; reconcile before retrying")
        }
        EscalationReply::Malformed => {
            EscalationStep::Stop("warning: reconcile human request receipt")
        }
    }
}

/// What the owner-side `route` state says about the create model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelChoice {
    /// No `model` key in the route: keep the prepared default (env or built-in model).
    Default,
    /// A non-blank model name: send it.
    Use(String),
    /// An explicit empty or blank string, or null: send no model, so the adapter chooses.
    Omit,
}

/// Reads `route.model`. A non-string value keeps the default (fail open to the prepared model).
pub fn model_choice(route: &Value) -> ModelChoice {
    match route.get("model") {
        None => ModelChoice::Default,
        Some(Value::String(model)) if !model.trim().is_empty() => ModelChoice::Use(model.clone()),
        Some(Value::String(_) | Value::Null) => ModelChoice::Omit,
        Some(_) => ModelChoice::Default,
    }
}

/// Applies the choice to the create request. `Default` returns the request unchanged.
pub fn create_with_model(mut create: Value, choice: &ModelChoice) -> Value {
    match choice {
        ModelChoice::Default => {}
        ModelChoice::Use(model) => create["model"] = json!(model),
        ModelChoice::Omit => {
            if let Some(object) = create.as_object_mut() {
                object.remove("model");
            }
        }
    }
    create
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_choice_table() {
        for (route, expected) in [
            (json!({"target":"owner"}), ModelChoice::Default),
            (json!({"model":"chatgpt-maha"}), ModelChoice::Use("chatgpt-maha".into())),
            (json!({"model":""}), ModelChoice::Omit),
            (json!({"model":"  "}), ModelChoice::Omit),
            (json!({"model":null}), ModelChoice::Omit),
            (json!({"model":42}), ModelChoice::Default),
            (json!(null), ModelChoice::Default),
        ] {
            assert_eq!(model_choice(&route), expected, "{route}");
        }
    }

    #[test]
    fn create_with_model_table() {
        let prepared = json!({"prompt":"p","model":"default","request_key":"k"});
        let without = json!({"prompt":"p","request_key":"k"});
        for (choice, expected) in [
            (ModelChoice::Default, prepared.clone()),
            (ModelChoice::Use("chatgpt-maha".into()), json!({"prompt":"p","model":"chatgpt-maha","request_key":"k"})),
            (ModelChoice::Omit, without.clone()),
        ] {
            assert_eq!(create_with_model(prepared.clone(), &choice), expected, "{choice:?}");
        }
        assert_eq!(create_with_model(without.clone(), &ModelChoice::Omit), without);
    }

    #[test]
    fn classify_relay_error_table() {
        for (text, expected) in [
            ("gptadmin_unavailable", RelayErrorClass::Unavailable),
            ("gptadmin_deadline", RelayErrorClass::Unavailable),
            ("owner_read_timeout", RelayErrorClass::Unavailable),
            ("relay call failed: gptadmin_deadline after 30s", RelayErrorClass::Unavailable),
            ("human_stop_held", RelayErrorClass::Held),
            ("human_stop_held: gptadmin_unavailable", RelayErrorClass::Held),
            ("gptadmin_create_pending", RelayErrorClass::Unavailable),
            ("gptadmin_create_not_sent", RelayErrorClass::Unavailable),
            ("gptadmin_outcome_unknown", RelayErrorClass::Manual),
            ("human_stop_held: gptadmin_outcome_unknown", RelayErrorClass::Held),
            ("gptadmin_tool_failed", RelayErrorClass::Other),
            ("gptadmin_invalid_response", RelayErrorClass::Other),
            ("invalid_request", RelayErrorClass::Other),
            ("", RelayErrorClass::Other),
        ] {
            assert_eq!(classify_relay_error(text), expected, "{text}");
        }
    }

    #[test]
    fn create_error_reply_table() {
        for (text, expected) in [
            ("gptadmin_unavailable", CreateReply::Unavailable),
            ("gptadmin_deadline", CreateReply::Unavailable),
            ("gptadmin_create_pending", CreateReply::Unavailable),
            ("gptadmin_create_not_sent", CreateReply::Unavailable),
            ("gptadmin_outcome_unknown", CreateReply::Unknown),
            ("gptadmin_tool_failed", CreateReply::Failed("gptadmin_tool_failed".into())),
            ("human_stop_held", CreateReply::Failed("human_stop_held".into())),
        ] {
            assert_eq!(create_error_reply(text), expected, "{text}");
        }
    }

    #[test]
    fn escalation_error_reply_table() {
        for (text, expected) in [
            ("gptadmin_unavailable", EscalationReply::Unavailable),
            ("gptadmin_deadline", EscalationReply::Unavailable),
            ("human_stop_held", EscalationReply::Held),
            ("invalid_request", EscalationReply::Rejected),
        ] {
            assert_eq!(escalation_error_reply(text), expected, "{text}");
        }
    }

    #[test]
    fn carried_escalation_table() {
        for (status, expected) in [
            (None, Carried::Fresh),
            (Some("other"), Carried::Fresh),
            (Some("pending"), Carried::Drain),
            (Some("done"), Carried::Finished),
        ] {
            assert_eq!(carried_escalation(status), expected, "{status:?}");
        }
    }

    #[test]
    fn create_deadline_table() {
        for (reset, current, expected) in [
            (1_000_000, 5, 1_900_000),
            (0, 5, 900_005),
            (0, 0, 900_000),
        ] {
            assert_eq!(create_deadline(reset, current), expected, "{reset} {current}");
        }
    }

    #[test]
    fn create_step_table() {
        let receipt = |child: Option<&str>, confirmed, top_unknown| CreateReply::Receipt {
            child: child.map(str::to_owned),
            confirmed,
            top_unknown,
        };
        let warn = CreateStep::Warn("warning: reconcile create receipt before resuming");
        for (reply, now, deadline, unsettled, expected) in [
            (CreateReply::Queued, 100, 1_000, 0, CreateStep::Wait(900)),
            (CreateReply::Queued, 990_000, 1_000_000, 0, CreateStep::Wait(10_000)),
            (CreateReply::Queued, 1_000_000, 1_000_000, 0, CreateStep::Escalate(Escalation::Deadline)),
            (CreateReply::Unknown, 5, 1_000_000, 0, CreateStep::Escalate(Escalation::ManualConfirm)),
            (CreateReply::Queued, 5, 100_000, 9, CreateStep::Wait(STEP_MS)),
            (CreateReply::Unavailable, 1_000_001, 1_000_000, 1, CreateStep::Escalate(Escalation::Deadline)),
            (CreateReply::Unavailable, 5, 100_000, 1, CreateStep::Wait(30_000)),
            (CreateReply::Unavailable, 5, 1_000_000, 4, CreateStep::Wait(240_000)),
            (CreateReply::Unavailable, 5, 100_000, 9, CreateStep::Wait(99_995)),
            (receipt(Some("child"), true, false), 0, 0, 0, CreateStep::Admitted("child".into())),
            (receipt(Some("child"), false, false), 0, 0, 0, warn.clone()),
            (receipt(None, true, false), 0, 0, 0, warn.clone()),
            (receipt(Some("child"), true, true), 0, 0, 0, warn),
            (
                CreateReply::Failed("boom".into()),
                0,
                0,
                0,
                CreateStep::Fail,
            ),
        ] {
            assert_eq!(create_step(&reply, now, deadline, unsettled), expected, "{reply:?} {unsettled}");
        }
    }

    #[test]
    fn create_retry_delay_table() {
        for (attempt, expected) in [
            (0, 30_000),
            (1, 30_000),
            (2, 60_000),
            (3, 120_000),
            (4, 240_000),
            (5, 300_000),
            (6, 300_000),
            (u32::MAX, 300_000),
        ] {
            assert_eq!(create_retry_delay(attempt), expected, "attempt {attempt}");
        }
    }

    #[test]
    fn reset_wait_table() {
        assert_eq!(effective_reset(0, 50), 50);
        assert_eq!(effective_reset(42, 50), 42);
        assert_eq!(reset_wait(0, 50), 0);
        assert_eq!(reset_wait(42, 50), 0);
        assert_eq!(reset_wait(80, 50), 30);
    }

    #[test]
    fn callback_step_table() {
        for (acked, now, reset, unreadable, expected) in [
            (true, 0, 0, 0, CallbackStep::Delivered),
            (true, 9_999_999, 1, 4, CallbackStep::Delivered),
            (false, 0, 0, 0, CallbackStep::Wait(STEP_MS)),
            (false, 899_999, 0, 0, CallbackStep::Wait(1)),
            (false, 900_000, 0, 0, CallbackStep::Escalate),
            (false, 1_000_000, 1_000_000, 0, CallbackStep::Wait(STEP_MS)),
            (false, 2_000_000, 1_000_000, 0, CallbackStep::Escalate),
            (false, 0, 0, 1, CallbackStep::Wait(30_000)),
            (false, 0, 0, 3, CallbackStep::Wait(120_000)),
            (false, 0, 0, 5, CallbackStep::Wait(300_000)),
            (false, 800_000, 0, 5, CallbackStep::Wait(100_000)),
            (false, 900_000, 0, 6, CallbackStep::Escalate),
        ] {
            assert_eq!(
                callback_step(acked, now, reset, unreadable),
                expected,
                "{acked} {now} {reset} {unreadable}"
            );
        }
    }

    #[test]
    fn escalation_step_table() {
        for (reply, attempt, expected) in [
            (EscalationReply::Created("h".into()), 1, EscalationStep::Done("h".into())),
            (EscalationReply::Unavailable, 1, EscalationStep::Wait(STEP_MS)),
            (EscalationReply::Unavailable, MAX_ESCALATION_ATTEMPTS - 1, EscalationStep::Wait(STEP_MS)),
            (
                EscalationReply::Unavailable,
                MAX_ESCALATION_ATTEMPTS,
                EscalationStep::Stop("warning: escalation persisted; reconcile on the next recovery"),
            ),
            (
                EscalationReply::Held,
                1,
                EscalationStep::Stop("warning: human stop held; escalation persisted without a fallback request"),
            ),
            (
                EscalationReply::Rejected,
                1,
                EscalationStep::Stop("warning: human request rejected; reconcile before retrying"),
            ),
            (
                EscalationReply::Malformed,
                1,
                EscalationStep::Stop("warning: reconcile human request receipt"),
            ),
        ] {
            assert_eq!(escalation_step(&reply, attempt), expected, "{reply:?} {attempt}");
        }
    }
}
