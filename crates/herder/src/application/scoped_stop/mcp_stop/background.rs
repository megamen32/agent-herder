//! Optional native background-command cleanup, separate from a turn receipt.
use super::*;
use crate::{
    application::reconcile::ReceiptBinding,
    store::intents::{NewIntent, PrepareResult},
};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub type BackgroundCommandStop = dyn Fn(&SessionAddress) -> BackgroundCommands + Send + Sync;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundCommands {
    NoneObserved,
    StillRunning(usize),
    Unverified,
    Unsupported,
}

impl BackgroundCommands {
    pub fn receipt(self) -> Value {
        match self {
            Self::NoneObserved => json!({
                "state":"none_running_observed",
                "limitation":"A result already being delivered may still wake the session; new background jobs are not blocked."
            }),
            Self::StillRunning(count) => json!({
                "state":"still_running","count":count,
                "warning":"Background commands are still running and may wake this session."
            }),
            Self::Unverified => json!({
                "state":"unverified",
                "warning":"Could not verify that background commands stopped; they may still wake this session."
            }),
            Self::Unsupported => json!({
                "state":"unsupported",
                "warning":"The native instance does not advertise quiet cancellation; background commands may still run."
            }),
        }
    }
}

fn event_digest(value: Value) -> String {
    Sha256::digest(value.to_string().as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn retained_receipt(payload: &str, previous: &str, result: Option<&str>) -> Value {
    if payload != previous {
        return json!({
            "state":"unverified",
            "warning":"This stop key belongs to a different stop; no background commands were cancelled by this request."
        });
    }
    result
        .and_then(|json| serde_json::from_str::<Value>(json).ok())
        .and_then(|value| value.get("background_commands").cloned())
        .unwrap_or_else(|| BackgroundCommands::Unverified.receipt())
}

impl<C> ScopedStopApplication<C> {
    pub(super) fn stop_background_commands(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
        request_key: &str,
        expected: Option<&str>,
        now: &str,
        control: &BackgroundCommandStop,
    ) -> Result<Value, GateError> {
        let Caller::Principal(principal) = identity.caller() else {
            return Err(GateError::Invalid);
        };
        let (address, generation) =
            self.authority
                .resolve_session(identity, &self.grants, session, &self.instance)?;
        // Use a separate key namespace: callers may reuse the original delivery
        // key for its stop, but this receipt does not describe that delivery.
        let intent = format!(
            "stop-background:{}",
            event_digest(json!([principal.id.0, session.0, request_key]))
        );
        let task = format!("task:{intent}");
        let payload = format!(
            "stop-background-v1:{}",
            event_digest(json!([
                address,
                generation,
                self.authority.generation,
                expected
            ]))
        );
        let (_gate, mut writer) = self.authority.lock_wait()?;
        let conn = writer.connection();
        let binding = ReceiptBinding {
            intent_id: &intent,
            principal: &principal.id.0,
            target_ref: &session.0,
            request_key,
            address: &address,
        };
        if !crate::application::scoped_stop::scope_identity_valid(
            conn,
            &binding,
            &generation,
            &self.authority.generation,
        )? {
            return Err(GateError::Invalid);
        }
        let previous: Option<(String, Option<String>)> = conn
            .query_row(
                "SELECT i.payload_hash,t.result_json FROM intents i JOIN tasks t ON t.task_id=i.task_id
                 WHERE i.intent_id=?1 AND i.principal=?2 AND i.target=?3 AND i.request_key=?1",
                params![intent, principal.id.0, session.0],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|_| GateError::Store)?;
        if let Some((hash, result)) = previous {
            return Ok(retained_receipt(&payload, &hash, result.as_deref()));
        }
        let held = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM humanstop_holds WHERE scope_ref='session:'||?1 AND released_at IS NULL)",
            [&session.0],
            |r| r.get::<_, bool>(0),
        ).map_err(|_| GateError::Store)?;
        let superseded = match expected {
            Some(key) => delivery_superseded_at(conn, &principal.id.0, session, key)?,
            None => false,
        };
        if !held || superseded {
            return Err(GateError::Invalid);
        }
        // Fence the event before even taking the native job snapshot. A retry
        // never takes a fresh snapshot, including when a process dies after
        // claiming the event but before it can store the readback.
        if !matches!(
            writer
                .prepare_intent(&NewIntent {
                    intent_id: &intent,
                    task_id: &task,
                    principal: &principal.id.0,
                    target: &session.0,
                    request_key: &intent,
                    payload_hash: &payload,
                    now,
                    retain_until: "9999-12-31T23:59:59Z",
                })
                .map_err(|_| GateError::Store)?,
            PrepareResult::Created { .. }
        ) || !writer
            .claim_dispatch(&intent, now)
            .map_err(|_| GateError::Store)?
        {
            return Err(GateError::Unavailable);
        }
        let jobs = control(&address);
        let receipt = jobs.receipt();
        let state = if jobs == BackgroundCommands::Unverified {
            "unknown"
        } else {
            "confirmed"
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
            params![
                task,
                json!({"background_commands":receipt}).to_string(),
                now
            ],
        )
        .map_err(|_| GateError::Store)?;
        tx.commit().map_err(|_| GateError::Store)?;
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_digest_uses_the_whole_event_identity() {
        let first = event_digest(json!(["a", "s", "key"]));
        assert_eq!(first, event_digest(json!(["a", "s", "key"])));
        for other in [
            json!(["b", "s", "key"]),
            json!(["a", "t", "key"]),
            json!(["a", "s", "other"]),
        ] {
            assert_ne!(first, event_digest(other));
        }
    }

    #[test]
    fn a_replay_reports_the_old_observation_or_warns_without_guessing() {
        let jobs = BackgroundCommands::StillRunning(2).receipt();
        let saved = json!({"background_commands":jobs}).to_string();
        assert_eq!(retained_receipt("scope", "scope", Some(&saved)), jobs);
        for pending in [None, Some("{}"), Some("not-json")] {
            assert_eq!(
                retained_receipt("scope", "scope", pending),
                BackgroundCommands::Unverified.receipt()
            );
        }
        assert_eq!(
            retained_receipt("new", "old", Some(&saved))["state"],
            "unverified"
        );
    }

    #[test]
    fn only_observed_clear_jobs_have_no_warning() {
        let cases = [
            (
                BackgroundCommands::NoneObserved,
                "none_running_observed",
                false,
            ),
            (BackgroundCommands::StillRunning(2), "still_running", true),
            (BackgroundCommands::Unverified, "unverified", true),
            (BackgroundCommands::Unsupported, "unsupported", true),
        ];
        for (status, state, warning) in cases {
            let receipt = status.receipt();
            assert_eq!(receipt["state"], state);
            assert_eq!(receipt["warning"].is_string(), warning);
        }
        assert_eq!(BackgroundCommands::StillRunning(2).receipt()["count"], 2);
        assert!(BackgroundCommands::NoneObserved.receipt()["limitation"].is_string());
    }
}
