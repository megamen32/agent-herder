//! Workflow observation over the existing AHAP session and message methods.
use crate::{
    adapters::ahap::AhapClient,
    error::{FAST_AGENT_LEGACY_INTERRUPTION, FAST_AGENT_RESTART_UNAVAILABLE},
    workflows::{
        remote_poll::{receipt_message_id, remote_observed_answer},
        AskObservation, WorkflowCompletion, WorkflowCompletionReader, WorkflowReadError,
    },
};
use serde_json::{json, Value};
use std::sync::Arc;

const REQUIRED: [&str; 6] = [
    "init",
    "createSession",
    "sendMessage",
    "getSession",
    "getSessionMessages",
    "cancelTurn",
];

fn supports_workflow(methods: &[&str], caps: &Value) -> bool {
    REQUIRED.iter().all(|method| methods.contains(method))
        && caps["statusFromSession"] == true
        && caps["cancelByInput"] == true
}

pub struct AhapWorkflowReader(Arc<AhapClient>);

impl AhapWorkflowReader {
    /// Both capabilities describe what the runner can prove about an exact turn.
    pub fn from_client(client: Arc<AhapClient>) -> Option<Self> {
        let methods: Vec<_> = REQUIRED
            .into_iter()
            .filter(|method| client.supports(method))
            .collect();
        supports_workflow(&methods, &client.capabilities()).then_some(Self(client))
    }
}

impl WorkflowCompletionReader for AhapWorkflowReader {
    fn harness(&self) -> &str {
        self.0.harness()
    }

    fn model_at_create(&self) -> bool {
        self.0.capabilities()["modelAtCreate"] == true
    }

    fn local_native_workflow_turns(&self, _selected: Option<&str>) -> bool {
        false
    }

    fn completion(
        &self,
        id: &str,
        last_message: Option<&str>,
    ) -> Result<Option<WorkflowCompletion>, String> {
        self.observe(id, None, last_message).outcome
    }

    fn observe(
        &self,
        id: &str,
        receipt: Option<&str>,
        last_message: Option<&str>,
    ) -> AskObservation {
        // Never answer an unbound question with the last reply in a session.
        let Some(prompt) = receipt.and_then(receipt_message_id) else {
            return AskObservation::default();
        };
        let Ok(session) = self.0.call("getSession", json!({"id": id})) else {
            return unavailable();
        };
        let state = turn_state(&session, self.harness(), id, &prompt);
        match state {
            TurnState::Pending => AskObservation::default(),
            TurnState::Invalid => AskObservation {
                read_error: Some(WorkflowReadError::InvalidResponse),
                ..AskObservation::default()
            },
            TurnState::Failed => AskObservation {
                terminal_turn: true,
                outcome: Err(terminal_diagnostic(self.harness(), &session).into()),
                ..AskObservation::default()
            },
            TurnState::Completed => {
                let Ok(messages) = self
                    .0
                    .call("getSessionMessages", json!({"id": id, "limit": 200}))
                else {
                    return unavailable();
                };
                completed_observation(messages, &prompt, last_message)
            }
        }
    }
}

// Only called after turn_state has matched the harness, session and receipt.
fn terminal_diagnostic(harness: &str, session: &Value) -> &'static str {
    match (harness, session["status"].as_str(), session["failure"].as_str()) {
        ("fast-agent", Some("failed"), Some(FAST_AGENT_RESTART_UNAVAILABLE)) => {
            FAST_AGENT_RESTART_UNAVAILABLE
        }
        ("fast-agent", Some("failed"), Some(FAST_AGENT_LEGACY_INTERRUPTION)) => {
            FAST_AGENT_LEGACY_INTERRUPTION
        }
        _ => "AHAP child turn failed or stopped",
    }
}

fn unavailable() -> AskObservation {
    AskObservation {
        read_error: Some(WorkflowReadError::ConnectionUnavailable),
        ..AskObservation::default()
    }
}

#[derive(Debug, PartialEq, Eq)]
enum TurnState {
    Pending,
    Invalid,
    Failed,
    Completed,
}

fn turn_state(session: &Value, harness: &str, id: &str, prompt: &str) -> TurnState {
    if session["id"].as_str() != Some(id) || session["harness"].as_str() != Some(harness) {
        return TurnState::Invalid;
    }
    let turn = session
        .pointer("/meta/nativeLastTurn")
        .unwrap_or(&session["nativeLastTurn"]);
    if session.pointer("/meta/nativeStateObserved") == Some(&Value::Bool(false))
        || turn["turnId"].as_str() != Some(prompt)
    {
        return TurnState::Pending;
    }
    match (session["status"].as_str(), turn["status"].as_str()) {
        (Some("idle" | "completed" | "finished"), Some("completed")) => TurnState::Completed,
        (
            Some("failed" | "stopped" | "error" | "systemError"),
            Some("failed" | "interrupted" | "stopped" | "error" | "systemError"),
        ) => TurnState::Failed,
        _ => TurnState::Pending,
    }
}

fn completed_observation(
    messages: Value,
    prompt: &str,
    last_message: Option<&str>,
) -> AskObservation {
    if !messages.is_array() {
        return AskObservation {
            read_error: Some(WorkflowReadError::InvalidResponse),
            ..AskObservation::default()
        };
    }
    let outcome = remote_observed_answer(
        &json!({"status":"idle","event":"completed"}),
        &json!({"messages":messages}),
        last_message,
        prompt,
    );
    AskObservation {
        terminal_turn: true,
        outcome,
        ..AskObservation::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_failed_fast_agent_restart_keeps_its_diagnostic() {
        let generic = "AHAP child turn failed or stopped";
        for (harness, status, failure, expected) in [
            ("fast-agent", "failed", FAST_AGENT_RESTART_UNAVAILABLE, FAST_AGENT_RESTART_UNAVAILABLE),
            ("fast-agent", "failed", FAST_AGENT_LEGACY_INTERRUPTION, FAST_AGENT_LEGACY_INTERRUPTION),
            ("fast-agent", "failed", "provider failed", generic),
            ("fast-agent", "stopped", FAST_AGENT_RESTART_UNAVAILABLE, generic),
            ("other", "failed", FAST_AGENT_RESTART_UNAVAILABLE, generic),
        ] {
            let session = json!({"status": status, "failure": failure});
            assert_eq!(terminal_diagnostic(harness, &session), expected);
        }
    }

    #[test]
    fn only_a_runner_with_exact_status_and_cancel_can_host() {
        let caps = json!({"statusFromSession": true, "cancelByInput": true});
        assert!(supports_workflow(&REQUIRED, &caps));
        assert!(!supports_workflow(&REQUIRED[..REQUIRED.len() - 1], &caps));
        assert!(!supports_workflow(
            &REQUIRED,
            &json!({"cancelByInput":true})
        ));
    }

    #[test]
    fn terminal_status_must_belong_to_this_session_and_prompt() {
        for (row, expected) in [
            (
                json!({"id":"s","harness":"test","status":"idle","nativeLastTurn":{"turnId":"input","status":"completed"}}),
                TurnState::Completed,
            ),
            (
                json!({"id":"s","harness":"test","status":"failed","nativeLastTurn":{"turnId":"input","status":"failed"}}),
                TurnState::Failed,
            ),
            (
                json!({"id":"s","harness":"test","status":"idle","nativeLastTurn":{"turnId":"another","status":"completed"}}),
                TurnState::Pending,
            ),
            (
                json!({"id":"s","harness":"test","status":"running","nativeLastTurn":{"turnId":"input","status":"completed"}}),
                TurnState::Pending,
            ),
            (
                json!({"id":"s","harness":"test","status":"idle","meta":{"nativeStateObserved":false,"nativeLastTurn":{"turnId":"input","status":"completed"}}}),
                TurnState::Pending,
            ),
            (
                json!({"id":"another","harness":"test","status":"idle","nativeLastTurn":{"turnId":"input","status":"completed"}}),
                TurnState::Invalid,
            ),
        ] {
            assert_eq!(turn_state(&row, "test", "s", "input"), expected);
        }
    }

    #[test]
    fn a_completed_turn_needs_its_own_final_answer() {
        let input = json!({"id":"input","role":"user","text":"prompt"});
        let partial = json!({"id":"partial","role":"assistant","text":"working"});
        let answer = json!({"id":"reply","role":"assistant","text":"answer","endTurn":true,"completionStatus":"finished_successfully"});
        let other = json!({"id":"other","role":"user","text":"different prompt"});
        for (messages, last, expected) in [
            (json!([input, answer]), None, Some("answer")),
            (json!([input, answer]), Some("reply"), None),
            (json!([input, partial]), None, None),
            (json!([input, other, answer]), None, None),
            (json!([other, answer]), None, None),
        ] {
            let outcome = completed_observation(messages, "input", last)
                .outcome
                .unwrap();
            assert_eq!(outcome.as_ref().map(|reply| reply.text.as_str()), expected);
        }
    }

    #[test]
    fn transport_failure_is_not_turn_failure() {
        assert_eq!(
            unavailable().read_error,
            Some(WorkflowReadError::ConnectionUnavailable)
        );
        assert!(!unavailable().terminal_turn);
    }
}
