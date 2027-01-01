//! Exact native interrupt for an OpenCode turn.
//!
//! The decisions here are pure: they map the HTTP reply and the worker join
//! result to an outcome. The effect shell runs the interrupt on its own thread
//! with a fresh runtime, because the caller (the MCP dispatch) is already
//! driving a runtime and a nested `block_on` panics.

use super::control::{InterruptOutcome, OpenCodeSessionControl};
use crate::{
    application::scoped_stop::{BoundedNativeInterrupt, InterruptAttempt},
    domain::address::SessionAddress,
};
use serde_json::Value;
use std::future::Future;

/// A session-scoped STOP accepts an explicit idle answer; an exact delivery
/// interrupt still requires `interrupted: true`.
pub(crate) fn outcome_from_reply(status: u16, body: Option<&Value>, idle_is_stopped: bool) -> InterruptOutcome {
    let confirmed = body.and_then(|value| value["interrupted"].as_bool())
        .is_some_and(|interrupted| interrupted || idle_is_stopped);
    match status {
        200..=299 if confirmed => InterruptOutcome::Interrupted,
        200..=299 => InterruptOutcome::OutcomeUnknown {
            reason: "OpenCode interrupt reply did not confirm the interruption".into(),
        },
        400..=499 => InterruptOutcome::DefinitelyNotSent {
            reason: format!("OpenCode interrupt returned HTTP {status}"),
        },
        _ => InterruptOutcome::OutcomeUnknown {
            reason: format!("OpenCode interrupt returned HTTP {status}"),
        },
    }
}

pub(crate) fn attempt_from_outcome(outcome: InterruptOutcome) -> InterruptAttempt {
    match outcome {
        InterruptOutcome::Interrupted => InterruptAttempt::Interrupted,
        InterruptOutcome::DefinitelyNotSent { .. } => InterruptAttempt::DefinitelyNotSent,
        InterruptOutcome::OutcomeUnknown { .. } => InterruptAttempt::OutcomeUnknown,
    }
}

/// `None` from the worker means no runtime could start, before any I/O. A
/// panicked worker may already have written, so it is UNKNOWN, never a resend.
pub(crate) fn outcome_from_join<E>(
    joined: Result<Option<InterruptOutcome>, E>,
) -> InterruptOutcome {
    match joined {
        Ok(Some(outcome)) => outcome,
        Ok(None) => InterruptOutcome::DefinitelyNotSent {
            reason: "OpenCode interrupt runtime could not start".into(),
        },
        Err(_) => InterruptOutcome::OutcomeUnknown {
            reason: "OpenCode interrupt worker panicked".into(),
        },
    }
}

fn run_isolated<T>(future: impl Future<Output = T>) -> Option<T> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()
        .map(|runtime| runtime.block_on(future))
}

impl BoundedNativeInterrupt for OpenCodeSessionControl {
    fn interrupt_exact(&self, target: &SessionAddress, native_turn_id: &str) -> InterruptAttempt {
        let joined = std::thread::scope(|scope| {
            scope
                .spawn(|| run_isolated(self.interrupt_session(target, native_turn_id.to_owned())))
                .join()
        });
        attempt_from_outcome(outcome_from_join(joined))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reply_confirms_only_an_explicit_interrupted_true() {
        let table: [(u16, Option<Value>, InterruptOutcome); 7] = [
            (
                200,
                Some(json!({"interrupted": true})),
                InterruptOutcome::Interrupted,
            ),
            (
                204,
                Some(json!({"interrupted": true})),
                InterruptOutcome::Interrupted,
            ),
            (
                200,
                Some(json!({"interrupted": false})),
                InterruptOutcome::OutcomeUnknown {
                    reason: "OpenCode interrupt reply did not confirm the interruption".into(),
                },
            ),
            (
                200,
                Some(json!({"interrupted": "yes"})),
                InterruptOutcome::OutcomeUnknown {
                    reason: "OpenCode interrupt reply did not confirm the interruption".into(),
                },
            ),
            (
                200,
                None,
                InterruptOutcome::OutcomeUnknown {
                    reason: "OpenCode interrupt reply did not confirm the interruption".into(),
                },
            ),
            (
                404,
                None,
                InterruptOutcome::DefinitelyNotSent {
                    reason: "OpenCode interrupt returned HTTP 404".into(),
                },
            ),
            (
                503,
                Some(json!({"interrupted": true})),
                InterruptOutcome::OutcomeUnknown {
                    reason: "OpenCode interrupt returned HTTP 503".into(),
                },
            ),
        ];
        for (status, body, expected) in table {
            assert_eq!(outcome_from_reply(status, body.as_ref(), false), expected);
            let session_stop = if status == 200 && body.as_ref().is_some_and(|v| v["interrupted"] == false) {
                InterruptOutcome::Interrupted
            } else {
                expected
            };
            assert_eq!(outcome_from_reply(status, body.as_ref(), true), session_stop);
        }
    }

    #[test]
    fn outcomes_map_to_the_adapter_attempt() {
        let table = [
            (InterruptOutcome::Interrupted, InterruptAttempt::Interrupted),
            (
                InterruptOutcome::DefinitelyNotSent { reason: "x".into() },
                InterruptAttempt::DefinitelyNotSent,
            ),
            (
                InterruptOutcome::OutcomeUnknown { reason: "x".into() },
                InterruptAttempt::OutcomeUnknown,
            ),
        ];
        for (outcome, expected) in table {
            assert_eq!(attempt_from_outcome(outcome), expected);
        }
    }

    #[test]
    fn join_result_never_turns_a_panic_into_a_definite_no_send() {
        assert_eq!(
            outcome_from_join::<&str>(Ok(Some(InterruptOutcome::Interrupted))),
            InterruptOutcome::Interrupted
        );
        assert!(matches!(
            outcome_from_join::<&str>(Ok(None)),
            InterruptOutcome::DefinitelyNotSent { .. }
        ));
        assert!(matches!(
            outcome_from_join::<&str>(Err("panic")),
            InterruptOutcome::OutcomeUnknown { .. }
        ));
    }
}
