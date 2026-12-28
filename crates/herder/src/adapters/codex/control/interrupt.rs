use std::{
    time::Instant,
};

use serde_json::json;

use crate::domain::{
    address::SessionAddress,
};

use super::{errors::*, status::*, types::*};

impl CodexControl {
    /// Interrupt exactly the caller-supplied native turn. This never chooses
    /// a different active turn and never retries a possibly-sent interrupt.
    pub fn interrupt_exact(
        &self,
        target: &SessionAddress,
        native_turn_id: &str,
    ) -> InterruptOutcome {
        if target.instance != self.instance {
            return InterruptOutcome::DefinitelyNotSent {
                reason: "Codex interrupt target does not belong to this configured instance".into(),
            };
        }
        if target.native_session_id.trim().is_empty()
            || target.native_session_id.len() > 4096
            || native_turn_id.trim().is_empty()
            || native_turn_id.len() > 4096
        {
            return InterruptOutcome::DefinitelyNotSent {
                reason: "Codex interrupt thread ID and turn ID must be non-empty and bounded"
                    .into(),
            };
        }

        let deadline = Instant::now()
            .checked_add(self.timeout)
            .unwrap_or_else(Instant::now);
        let Ok(mut state) = self.state.try_lock() else {
            return InterruptOutcome::DefinitelyNotSent {
                reason: "Codex control connection is busy or unavailable".into(),
            };
        };
        let before = match read_turn_status(
            &mut state.connection,
            &target.native_session_id,
            native_turn_id,
            deadline,
        ) {
            Ok(Some(status)) if status == "inProgress" => status,
            Ok(Some(status)) => {
                return InterruptOutcome::DefinitelyNotSent {
                    reason: format!("Codex turn {native_turn_id} is not active (status {status})"),
                };
            }
            Ok(None) => {
                return InterruptOutcome::DefinitelyNotSent {
                    reason: format!("Codex turn {native_turn_id} was not found in thread history"),
                };
            }
            Err(error) => {
                return InterruptOutcome::DefinitelyNotSent {
                    reason: format!("could not verify exact Codex turn before interrupt: {error}"),
                };
            }
        };
        debug_assert_eq!(before, "inProgress");

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return InterruptOutcome::DefinitelyNotSent {
                reason: "interrupt deadline elapsed before send".into(),
            };
        }
        // Reserve part of the single deadline for an exact readback if the
        // acknowledgement is lost. This never repeats the interrupt.
        let send_timeout = remaining / 2;
        match state.connection.request(
            "turn/interrupt",
            json!({"threadId": target.native_session_id, "turnId": native_turn_id}),
            send_timeout,
        ) {
            Ok(_) => InterruptOutcome::Interrupted,
            Err(error) if definitely_not_sent(&error) => InterruptOutcome::DefinitelyNotSent {
                reason: error.to_string(),
            },
            Err(error) => {
                // The request may have reached Codex. Perform only read-only
                // lookup of the same turn; never repeat turn/interrupt.
                match read_turn_status(
                    &mut state.connection,
                    &target.native_session_id,
                    native_turn_id,
                    deadline,
                ) {
                    Ok(Some(status)) if status == "interrupted" => InterruptOutcome::Interrupted,
                    Ok(status) => InterruptOutcome::OutcomeUnknown {
                        reason: format!(
                            "interrupt result is unknown after {error}; exact turn readback status: {}",
                            status.as_deref().unwrap_or("not found")
                        ),
                    },
                    Err(read_error) => InterruptOutcome::OutcomeUnknown {
                        reason: format!(
                            "interrupt result is unknown after {error}; readback failed: {read_error}"
                        ),
                    },
                }
            }
        }
    }
}
