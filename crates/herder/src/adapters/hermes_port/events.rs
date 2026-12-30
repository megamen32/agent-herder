//! Pure AHAP event decisions for Hermes CLI jobs (TS `emitEvent` sites in `adapter.ts`).
//! Callers pass the session id and timestamp; the edge (`sink.rs`) sends the result.
use crate::adapters::ahap_contract::{AgentStatus, EventKind, HarnessEvent};
use serde_json::json;

const HARNESS: &str = "hermes";

/// TS `finishJob` / `stopJob`: a completed or cancelled job is `turn.completed`; anything else failed.
pub(super) fn turn_outcome(reason: &str) -> (EventKind, AgentStatus) {
    match reason {
        "completed" => (EventKind::TurnCompleted, AgentStatus::Idle),
        "cancelled" => (EventKind::TurnCompleted, AgentStatus::Stopped),
        _ => (EventKind::TurnFailed, AgentStatus::Error),
    }
}

fn base(kind: EventKind, session: &str, at: &str) -> HarnessEvent {
    HarnessEvent {
        kind,
        harness: HARNESS.into(),
        session_id: Some(session.into()),
        at: Some(at.into()),
        native_type: None,
        status: None,
        message_id: None,
        permission_id: None,
        completion_state: None,
        data: None,
    }
}

fn native(
    mut event: HarnessEvent,
    native_type: String,
    status: Option<AgentStatus>,
) -> HarnessEvent {
    event.native_type = Some(native_type);
    event.status = status;
    event
}

pub(super) fn created(session: &str, at: &str) -> HarnessEvent {
    native(
        base(EventKind::SessionCreated, session, at),
        "cli-job-created".into(),
        Some(AgentStatus::Idle),
    )
}

pub(super) fn started(session: &str, at: &str) -> HarnessEvent {
    native(
        base(EventKind::TurnStarted, session, at),
        "cli-job-start".into(),
        Some(AgentStatus::Running),
    )
}

/// One rendered progress line from the job's stdout or stderr.
pub(super) fn output(session: &str, stream: &str, at: &str) -> HarnessEvent {
    native(
        base(EventKind::MessageUpdated, session, at),
        format!("cli-{stream}"),
        None,
    )
}

pub(super) fn finished(session: &str, input: &str, reason: &str, at: &str) -> HarnessEvent {
    let (kind, status) = turn_outcome(reason);
    let mut event = native(base(kind, session, at), format!("cli-{reason}"), Some(status));
    let outcome = match reason {
        "completed" => "completed",
        "cancelled" => "stopped",
        _ => "failed",
    };
    event.completion_state = serde_json::from_value(json!({
        "sessionId":session, "turnId":input, "state":"finished", "outcome":outcome,
        "finishedAt":at, "lastAssistantMessage":null,
    })).ok();
    event
}

pub(super) fn model_changed(session: &str, model: &str, at: &str) -> HarnessEvent {
    let mut event = native(
        base(EventKind::ModelChanged, session, at),
        "cli-model-change".into(),
        None,
    );
    event.data = serde_json::from_value(json!({ "model": model })).ok();
    event
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: &str = "2026-12-20T00:00:00+00:00";

    #[test]
    fn turn_outcome_table() {
        for (reason, kind, status) in [
            ("completed", EventKind::TurnCompleted, AgentStatus::Idle),
            ("cancelled", EventKind::TurnCompleted, AgentStatus::Stopped),
            ("timeout", EventKind::TurnFailed, AgentStatus::Error),
            ("stalled", EventKind::TurnFailed, AgentStatus::Error),
            ("error", EventKind::TurnFailed, AgentStatus::Error),
        ] {
            assert_eq!(turn_outcome(reason), (kind, status), "{reason}");
        }
    }

    #[test]
    fn job_events_match_ts_shapes() {
        let cases = [
            (
                started("s", AT),
                json!({"kind":"turn.started","harness":"hermes","sessionId":"s","at":AT,"nativeType":"cli-job-start","status":"running"}),
            ),
            (
                created("s", AT),
                json!({"kind":"session.created","harness":"hermes","sessionId":"s","at":AT,"nativeType":"cli-job-created","status":"idle"}),
            ),
            (
                output("s", "stderr", AT),
                json!({"kind":"message.updated","harness":"hermes","sessionId":"s","at":AT,"nativeType":"cli-stderr"}),
            ),
            (
                finished("s", "i", "timeout", AT),
                json!({"kind":"turn.failed","harness":"hermes","sessionId":"s","at":AT,"nativeType":"cli-timeout","status":"error","completionState":{"sessionId":"s","turnId":"i","state":"finished","outcome":"failed","finishedAt":AT,"lastAssistantMessage":null}}),
            ),
            (
                finished("s", "i", "cancelled", AT),
                json!({"kind":"turn.completed","harness":"hermes","sessionId":"s","at":AT,"nativeType":"cli-cancelled","status":"stopped","completionState":{"sessionId":"s","turnId":"i","state":"finished","outcome":"stopped","finishedAt":AT,"lastAssistantMessage":null}}),
            ),
            (
                model_changed("s", "m-1", AT),
                json!({"kind":"model.changed","harness":"hermes","sessionId":"s","at":AT,"nativeType":"cli-model-change","data":{"model":"m-1"}}),
            ),
        ];
        for (event, expected) in cases {
            assert_eq!(serde_json::to_value(event).unwrap(), expected);
        }
    }
}
