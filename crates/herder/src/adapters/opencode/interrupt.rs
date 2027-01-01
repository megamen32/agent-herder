//! Exact native interrupt for an OpenCode turn.
//!
//! The decisions here are pure: they map the HTTP reply and the worker join
//! result to an outcome. The effect shell runs the interrupt on its own thread
//! with a fresh runtime, because the caller (the MCP dispatch) is already
//! driving a runtime and a nested `block_on` panics.

use super::control::{InterruptOutcome, OpenCodeSessionControl};
use crate::{
    application::scoped_stop::{BoundedNativeInterrupt, InterruptAttempt, NativeSessionStop},
    domain::address::SessionAddress,
};
use serde_json::Value;
use std::future::Future;

/// Only an explicit `interrupted: true` on a success reply confirms the stop.
pub(crate) fn outcome_from_reply(status: u16, body: Option<&Value>) -> InterruptOutcome {
    let confirmed = body.and_then(|value| value["interrupted"].as_bool()) == Some(true);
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

fn session_interrupt_status(active: Option<bool>, interrupted: Option<InterruptOutcome>) -> &'static str {
    match (active, interrupted) {
        (Some(false), _) => "not_needed_idle",
        (_, Some(InterruptOutcome::Interrupted)) => "acknowledged",
        (_, Some(InterruptOutcome::DefinitelyNotSent { .. })) => "not_sent",
        _ => "required_or_reconcile",
    }
}

impl BoundedNativeInterrupt for OpenCodeSessionControl {
    fn supports_session_stop(&self) -> bool {
        self.connection().api().has_quiet_jobs
    }

    fn stop_native_session(&self, target: &SessionAddress) -> NativeSessionStop {
        let connection = self.connection();
        let reply = std::thread::scope(|scope| {
            scope.spawn(|| run_isolated(async {
                let background_commands = super::background::cancel_quietly(connection, target).await;
                let reader = super::read::OpenCodeSessionReader::new(connection.clone());
                let (active, interrupted) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    let active = reader.active_ids().await.ok()
                        .map(|ids| ids.contains(&target.native_session_id));
                    let interrupted = if active == Some(true) {
                        Some(self.interrupt_session(target, "herder-stop-interrupt").await)
                    } else {
                        None
                    };
                    (active, interrupted)
                }).await.unwrap_or_default();
                NativeSessionStop {
                    background_commands,
                    native_interrupt: session_interrupt_status(active, interrupted),
                }
            })).join()
        });
        reply.ok().flatten().unwrap_or(NativeSessionStop {
            background_commands: crate::application::scoped_stop::BackgroundCommands::Unconfirmed,
            native_interrupt: "required_or_reconcile",
        })
    }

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
    fn idle_must_be_observed_and_interrupt_must_be_confirmed() {
        assert_eq!(session_interrupt_status(Some(false), None), "not_needed_idle");
        assert_eq!(session_interrupt_status(None, None), "required_or_reconcile");
        assert_eq!(session_interrupt_status(Some(true), Some(InterruptOutcome::Interrupted)), "acknowledged");
        assert_eq!(session_interrupt_status(Some(true), Some(InterruptOutcome::DefinitelyNotSent {
            reason: "refused".into(),
        })), "not_sent");
    }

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
            assert_eq!(outcome_from_reply(status, body.as_ref()), expected);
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
