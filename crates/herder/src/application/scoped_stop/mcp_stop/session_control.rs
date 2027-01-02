//! A session-scoped native STOP, distinct from interrupting an exact delivery.
use crate::{
    application::scoped_stop::{GateError, InterruptAttempt},
    domain::address::{SessionAddress, SessionRef},
    store::{
        Writer,
        intents::{NewIntent, PrepareResult},
    },
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BackgroundStop {
    Stopped,
    StillRunning { count: usize },
    Unconfirmed,
    Unsupported,
}

pub struct NativeStopReport {
    pub interrupt: InterruptAttempt,
    pub background_jobs: BackgroundStop,
}

/// The native owner advertises this port only when it can stop the addressed
/// session without requiring an older delivery receipt.
pub trait BoundedSessionStop: Send + Sync {
    fn stop_session(&self, address: &SessionAddress) -> NativeStopReport;
}

impl NativeStopReport {
    fn receipt(self, session: &SessionRef) -> Value {
        let interrupt = match self.interrupt {
            InterruptAttempt::Interrupted => "acknowledged",
            InterruptAttempt::DefinitelyNotSent => "not_sent",
            InterruptAttempt::OutcomeUnknown => "required_or_reconcile",
        };
        let mut result = json!({
            "session_ref":session.0, "hold":"active",
            "native_interrupt":interrupt, "background_jobs":self.background_jobs,
        });
        if interrupt == "acknowledged" && self.background_jobs == BackgroundStop::Stopped {
            result["effect"] = json!("confirmed");
        }
        result
    }
}

pub(super) struct SessionStopIntent<'a> {
    pub(super) principal: &'a str,
    pub(super) session: &'a SessionRef,
    pub(super) address: &'a SessionAddress,
    pub(super) request_key: &'a str,
    pub(super) binding_generation: &'a str,
}

fn digest(value: Value) -> String {
    Sha256::digest(value.to_string().as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl SessionStopIntent<'_> {
    fn payload(&self) -> String {
        format!(
            "session-stop-v1:{}",
            digest(json!([self.address, self.binding_generation]))
        )
    }

    /// Check the exact request binding before recreating a hold or affecting
    /// any jobs from a later prompt. A lost native reply is not a new STOP.
    pub(super) fn previous(&self, connection: &Connection) -> Result<Option<Value>, GateError> {
        let row: Option<(String, Option<String>)> = connection.query_row(
            "SELECT i.payload_hash,t.result_json FROM intents i JOIN tasks t ON t.task_id=i.task_id
             WHERE i.principal=?1 AND i.target=?2 AND i.request_key=?3",
            params![self.principal, self.session.0, self.request_key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional().map_err(|_| GateError::Store)?;
        let payload = self.payload();
        Ok(row.map(|(hash, result)| {
            if hash != payload {
                return json!({"code":"request_key_conflict","effect":"none"});
            }
            result
                .and_then(|r| serde_json::from_str(&r).ok())
                .unwrap_or_else(|| {
                    NativeStopReport {
                        interrupt: InterruptAttempt::OutcomeUnknown,
                        background_jobs: BackgroundStop::Unconfirmed,
                    }
                    .receipt(self.session)
                })
        }))
    }

    /// Run under the pinned authority gate, after the hold is committed.
    /// No transaction spans the native call.
    pub(super) fn dispatch(
        &self,
        writer: &mut Writer,
        control: &dyn BoundedSessionStop,
        now: &str,
    ) -> Result<Value, GateError> {
        let intent = format!(
            "session-stop:{}",
            digest(json!([self.principal, self.session.0, self.request_key]))
        );
        let task = format!("task:{intent}");
        let prepared = writer
            .prepare_intent(&NewIntent {
                intent_id: &intent,
                task_id: &task,
                principal: self.principal,
                target: &self.session.0,
                request_key: self.request_key,
                payload_hash: &self.payload(),
                now,
                retain_until: "9999-12-31T23:59:59Z",
            })
            .map_err(|_| GateError::Store)?;
        if !matches!(prepared, PrepareResult::Created { .. })
            || !writer
                .claim_dispatch(&intent, now)
                .map_err(|_| GateError::Store)?
        {
            return Err(GateError::Unavailable);
        }
        let receipt = control.stop_session(self.address).receipt(self.session);
        let state = if receipt["effect"] == "confirmed" {
            "confirmed"
        } else {
            "unknown"
        };
        let tx = writer
            .connection_mut()
            .transaction()
            .map_err(|_| GateError::Store)?;
        tx.execute(
            "UPDATE intents SET state=?2,updated_at=?3 WHERE intent_id=?1",
            params![intent, state, now],
        )
        .map_err(|_| GateError::Store)?;
        tx.execute(
            "UPDATE tasks SET status='completed',result_json=?2,updated_at=?3 WHERE task_id=?1",
            params![task, receipt.to_string(), now],
        )
        .map_err(|_| GateError::Store)?;
        tx.commit().map_err(|_| GateError::Store)?;
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::address::{InstanceRef, NodeRef};

    #[test]
    fn a_stop_receipt_distinguishes_the_hold_from_native_cleanup() {
        use BackgroundStop::*;
        for (interrupt, jobs, label, confirmed) in [
            (InterruptAttempt::Interrupted, Stopped, "acknowledged", true),
            (
                InterruptAttempt::OutcomeUnknown,
                Stopped,
                "required_or_reconcile",
                false,
            ),
            (
                InterruptAttempt::DefinitelyNotSent,
                Unconfirmed,
                "not_sent",
                false,
            ),
            (
                InterruptAttempt::Interrupted,
                StillRunning { count: 2 },
                "acknowledged",
                false,
            ),
            (
                InterruptAttempt::Interrupted,
                Unsupported,
                "acknowledged",
                false,
            ),
        ] {
            let receipt = NativeStopReport {
                interrupt,
                background_jobs: jobs,
            }
            .receipt(&SessionRef("chat".into()));
            assert_eq!(receipt["hold"], "active");
            assert_eq!(receipt["native_interrupt"], label);
            assert_eq!(receipt["background_jobs"], json!(jobs));
            assert_eq!(receipt["effect"] == "confirmed", confirmed);
        }
    }

    #[test]
    fn stop_key_payload_is_bound_to_the_native_address_and_generation() {
        let session = SessionRef("chat".into());
        let target = SessionAddress {
            instance: InstanceRef {
                node: NodeRef("node".into()),
                instance_id: "instance".into(),
            },
            native_session_id: "native-id".into(),
        };
        let swapped = SessionAddress {
            native_session_id: "different".into(),
            ..target.clone()
        };
        let stop = SessionStopIntent {
            principal: "owner",
            session: &session,
            address: &target,
            request_key: "key",
            binding_generation: "g1",
        };
        let payload = stop.payload();
        assert_eq!(stop.payload(), payload);
        assert!(payload.starts_with("session-stop-v1:"));
        assert_ne!(
            SessionStopIntent {
                binding_generation: "g2",
                ..stop
            }
            .payload(),
            payload
        );
        assert_ne!(
            SessionStopIntent {
                address: &swapped,
                ..stop
            }
            .payload(),
            payload
        );
        assert_eq!(
            digest(Value::Null),
            "74234e98afe7498fb5daf1f36ac2d78acc339464f950703b8c019892f982b90b"
        );
    }
}
