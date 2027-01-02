//! Durable session-wide stop, only for adapters that explicitly advertise it.
use super::*;
use crate::{
    application::{
        reconcile::ReceiptBinding,
        scoped_stop::{BackgroundCommands, NativeSessionStop},
    },
    store::intents::{NewIntent, PrepareResult},
};
use serde_json::Value;
use sha2::{Digest, Sha256};

fn stop_payload(address: &SessionAddress, generation: &str) -> String {
    format!(
        "session-stop-v1:{:x}",
        Sha256::digest(json!([address, generation]).to_string().as_bytes())
    )
}

fn retained_result(session: &str, expected: &str, actual: &str, result: Option<String>) -> Value {
    if actual != expected {
        return json!({"code":"request_key_conflict","effect":"none"});
    }
    result
        .and_then(|result| serde_json::from_str(&result).ok())
        .unwrap_or_else(|| {
            json!({"session_ref":session,"hold":"active","background_commands":"unconfirmed",
               "native_interrupt":"required_or_reconcile"})
        })
}

fn stop_receipt(session: &SessionRef, native: NativeSessionStop) -> (&'static str, Value) {
    let state = match (native.background_commands, native.native_interrupt) {
        (BackgroundCommands::NoneRunning, "acknowledged" | "not_needed_idle") => "confirmed",
        _ => "unknown",
    };
    (
        state,
        json!({"session_ref":session.0,"hold":"active","effect":state,
        "background_commands":native.background_commands,"native_interrupt":native.native_interrupt}),
    )
}

impl ScopedAuthority {
    pub(super) fn stop_native_session(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        key: &str,
        now: &str,
        control: &dyn BoundedNativeInterrupt,
    ) -> Result<Value, GateError> {
        let Caller::Principal(principal) = identity.caller() else {
            return Err(GateError::Invalid);
        };
        let principal = &principal.id.0;
        let (address, generation) = self.resolve_session(identity, grants, session, instance)?;
        let intent = format!(
            "session-stop:{:x}",
            Sha256::digest(json!([principal, session.0, key]).to_string().as_bytes())
        );
        let task = format!("task:{intent}");
        let payload = stop_payload(&address, &generation);
        // This legacy "request key" may also be the original delivery key.
        // Fence the stop in its own namespace, not in the delivery's intent.
        let binding = ReceiptBinding {
            intent_id: &intent,
            principal,
            target_ref: &session.0,
            request_key: &intent,
            address: &address,
        };
        super::super::authorize_session(identity, grants, &binding)?;
        let (_gate, mut writer) = self.lock_wait()?;
        if !super::super::scope_identity_valid(
            writer.connection(),
            &binding,
            &generation,
            &self.generation,
        )? {
            return Err(GateError::Invalid);
        }
        let previous: Option<(String, Option<String>)> = writer.connection().query_row(
            "SELECT i.payload_hash,t.result_json FROM intents i JOIN tasks t ON t.task_id=i.task_id
             WHERE i.principal=?1 AND i.target=?2 AND i.request_key=?3",
            params![principal,session.0,intent], |r| Ok((r.get(0)?,r.get(1)?)),
        ).optional().map_err(|_| GateError::Store)?;
        if let Some((hash, result)) = previous {
            return Ok(retained_result(&session.0, &payload, &hash, result));
        }
        let tx = writer
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| GateError::Store)?;
        write_session_hold(&tx, session, now)?;
        tx.commit().map_err(|_| GateError::Store)?;

        if !matches!(
            writer
                .prepare_intent(&NewIntent {
                    intent_id: &intent,
                    task_id: &task,
                    principal,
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
        let (state, result) = stop_receipt(session, control.stop_native_session(&address));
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
            params![task, result.to_string(), now],
        )
        .map_err(|_| GateError::Store)?;
        tx.commit().map_err(|_| GateError::Store)?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::address::NodeRef;

    #[test]
    fn stop_keys_are_bound_to_the_exact_scope_generation() {
        let mut address = SessionAddress {
            instance: InstanceRef {
                node: NodeRef("n".into()),
                instance_id: "i".into(),
            },
            native_session_id: "ses_1".into(),
        };
        let first = stop_payload(&address, "g1");
        assert_ne!(first, stop_payload(&address, "g2"));
        address.native_session_id = "ses_2".into();
        assert_ne!(first, stop_payload(&address, "g1"));
    }

    #[test]
    fn still_running_is_visible_even_if_the_turn_was_interrupted() {
        for (background_commands, native_interrupt, expected) in [
            (
                BackgroundCommands::NoneRunning,
                "not_needed_idle",
                "confirmed",
            ),
            (BackgroundCommands::StillRunning, "acknowledged", "unknown"),
            (
                BackgroundCommands::NoneRunning,
                "required_or_reconcile",
                "unknown",
            ),
        ] {
            let session = SessionRef("s".into());
            let (state, receipt) = stop_receipt(
                &session,
                NativeSessionStop {
                    background_commands,
                    native_interrupt,
                },
            );
            assert_eq!(state, expected);
            assert_eq!(receipt["background_commands"], json!(background_commands));
            assert_eq!(receipt["hold"], "active");
        }
    }

    #[test]
    fn only_a_matching_stop_replays_its_receipt() {
        assert_eq!(
            retained_result("s", "a", "b", None)["code"],
            "request_key_conflict"
        );
        assert_eq!(
            retained_result("s", "a", "a", None)["background_commands"],
            "unconfirmed"
        );
        assert_eq!(
            retained_result("s", "a", "a", Some(r#"{"hold":"active"}"#.into()))["hold"],
            "active"
        );
    }
}
