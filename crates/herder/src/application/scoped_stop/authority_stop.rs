//! Stop and exact native interrupt paths for the scoped gate.
use super::*;

impl ScopedAuthority {
    /// Stops any registered scope, including global or ancestor scopes. A stop
    /// after a possible handoff needs an exact native interrupt or reconciliation.
    pub fn stop(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        scope: &str,
        reason: &str,
        now: &str,
    ) -> Result<StopDisposition, GateError> {
        let resource = if scope == "global" {
            PrivateResource::Resource("humanstop:global".into())
        } else if let Some(reference) = scope.strip_prefix("session:") {
            if reference.is_empty() {
                return Err(GateError::Invalid);
            }
            PrivateResource::Session(SessionRef(reference.into()))
        } else {
            PrivateResource::Resource(format!("humanstop:scope:{scope}"))
        };
        identity
            .authorize(grants, &resource, Action::Write)
            .map_err(|_| GateError::Invalid)?;
        let (_gate, mut writer) = self.lock_wait()?;
        let tx = writer
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| GateError::Store)?;
        let valid: bool = tx
            .query_row(
                "SELECT ?1='global' OR EXISTS(SELECT 1 FROM humanstop_scopes WHERE scope_ref=?1)",
                [scope],
                |r| r.get(0),
            )
            .map_err(|_| GateError::Store)?;
        if !valid || reason.is_empty() || now.is_empty() {
            return Err(GateError::Invalid);
        }
        tx.execute("INSERT INTO humanstop_holds(scope_ref,reason,created_at,released_at) VALUES (?1,?2,?3,NULL) ON CONFLICT(scope_ref) DO UPDATE SET reason=excluded.reason,created_at=excluded.created_at,released_at=NULL",params![scope,reason,now]).map_err(|_|GateError::Store)?;
        process_automation::cancel_for_stop(&tx, scope, now)?;
        wait_automation::cancel_for_stop(&tx, scope, now)?;
        let possible: bool=tx.query_row(&"SELECT EXISTS(SELECT 1 FROM intents i JOIN humanstop_scopes s ON s.session_ref=i.target WHERE s.scope_ref=?1 AND i.state IN ('dispatching','admitted','unknown','confirmed') AND NOT ({RENAME_METADATA}))".replace("{RENAME_METADATA}",session_rename::RENAME_METADATA), [scope], |r|r.get(0)).map_err(|_|GateError::Store)?;
        tx.commit().map_err(|_| GateError::Store)?;
        Ok(if possible {
            StopDisposition::InterruptOrReconcileRequired
        } else {
            StopDisposition::HeldBeforeHandoff
        })
    }
    /// Session-specific stop followed by an exact interrupt only when the
    /// authoritative store has the original bound native receipt. A missing
    /// receipt or lost interrupt reply is UNKNOWN and never a resend signal.
    pub fn stop_session_and_interrupt<C: BoundedNativeInterrupt>(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        b: &ReceiptBinding<'_>,
        reason: &str,
        now: &str,
        control: &C,
    ) -> Result<InterruptDisposition, GateError> {
        authorize_session(identity, grants, b)?;
        let scope = format!("session:{}", b.target_ref);
        {
            let (_guard, writer) = self.lock_wait()?;
            if let crate::application::reconcile::StoredReceipt::Found(receipt) = writer
                .load_native_receipt(b)
                .map_err(|_| GateError::Store)?
            {
                let existing: Option<(String, String)> = writer
                    .connection()
                    .query_row(
                        "SELECT native_turn_id,state FROM humanstop_interrupts WHERE intent_id=?1 OR (session_ref=?2 AND native_turn_id=?3)",
                        params![b.intent_id,b.target_ref,receipt.native_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(|_| GateError::Store)?;
                if let Some((turn, state)) = existing {
                    return Ok(match (turn == receipt.native_id, state.as_str()) {
                        (true, "acknowledged") => InterruptDisposition::InterruptAcknowledged,
                        (true, "not_sent") => InterruptDisposition::InterruptNotSent,
                        _ => InterruptDisposition::InterruptUnknown,
                    });
                }
            }
        }
        let status = self.stop(identity, grants, &scope, reason, now)?;
        if status == StopDisposition::HeldBeforeHandoff {
            return Ok(InterruptDisposition::HeldBeforeHandoff);
        }
        let (_guard, mut writer) = self.lock_wait()?;
        let receipt = match writer
            .load_native_receipt(b)
            .map_err(|_| GateError::Store)?
        {
            crate::application::reconcile::StoredReceipt::Found(receipt) => receipt,
            crate::application::reconcile::StoredReceipt::Unknown => {
                return Ok(InterruptDisposition::InterruptUnknown);
            }
        };
        let tx = writer
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| GateError::Store)?;
        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT native_turn_id,state FROM humanstop_interrupts WHERE intent_id=?1 OR (session_ref=?2 AND native_turn_id=?3)",
                params![b.intent_id,b.target_ref,receipt.native_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|_| GateError::Store)?;
        if let Some((turn, state)) = existing {
            return Ok(match (turn == receipt.native_id, state.as_str()) {
                (true, "acknowledged") => InterruptDisposition::InterruptAcknowledged,
                (true, "not_sent") => InterruptDisposition::InterruptNotSent,
                _ => InterruptDisposition::InterruptUnknown,
            });
        }
        tx.execute("INSERT INTO humanstop_interrupts(intent_id,session_ref,native_turn_id,state,updated_at) VALUES (?1,?2,?3,'dispatching',?4)",params![b.intent_id,b.target_ref,receipt.native_id,now]).map_err(|_|GateError::Store)?;
        tx.commit().map_err(|_| GateError::Store)?;
        // The hold and the unique interrupt intent are durable before native IO.
        // There is no transaction during the bounded wait; the gate stays held.
        let (state, disposition) = match control
            .interrupt_exact(&receipt.target, &receipt.native_id)
        {
            InterruptAttempt::Interrupted => {
                ("acknowledged", InterruptDisposition::InterruptAcknowledged)
            }
            InterruptAttempt::DefinitelyNotSent => {
                ("not_sent", InterruptDisposition::InterruptNotSent)
            }
            InterruptAttempt::OutcomeUnknown => ("unknown", InterruptDisposition::InterruptUnknown),
        };
        writer.connection().execute("UPDATE humanstop_interrupts SET state=?2,updated_at=?3 WHERE intent_id=?1 AND state='dispatching'",params![b.intent_id,state,now]).map_err(|_|GateError::Store)?;
        Ok(disposition)
    }
    /// Find the exact durable native receipt to interrupt for one session.
    /// Prefer a matching request key when a caller supplies one, then use the
    /// newest stored receipt. Invalid or missing receipts are skipped and never
    /// become permission to send a new native command.
    pub fn find_native_interrupt_binding(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &crate::domain::address::InstanceRef,
        preferred_request_key: &str,
        require_exact: bool,
    ) -> Result<Option<NativeInterruptBinding>, GateError> {
        let (address, _) = self.resolve_session_read(identity, grants, session, instance)?;
        // A stop waits for a busy gate, as `stop` does: a refusal would leave the agent working.
        let (_gate, writer) = self.lock_wait()?;
        let principal = match identity.caller() {
            Caller::Principal(principal) => principal.id.0.clone(),
            _ => return Err(GateError::Invalid),
        };
        let mut statement = writer
            .connection()
            .prepare(
                "SELECT intent_id,request_key FROM intents WHERE principal=?1 AND target=?2 AND native_receipt IS NOT NULL AND state IN ('dispatching','admitted','unknown','confirmed') AND (?4=0 OR request_key=?3) ORDER BY CASE WHEN request_key=?3 THEN 0 ELSE 1 END, updated_at DESC, intent_id DESC",
            )
            .map_err(|_| GateError::Store)?;
        let rows = statement
            .query_map(
                params![principal, session.0, preferred_request_key, require_exact],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .map_err(|_| GateError::Store)?;
        for row in rows {
            let (intent_id, request_key) = row.map_err(|_| GateError::Store)?;
            let binding = ReceiptBinding {
                intent_id: &intent_id,
                principal: &principal,
                target_ref: &session.0,
                request_key: &request_key,
                address: &address,
            };
            if let StoredReceipt::Found(receipt) =
                load_native_receipt(writer.connection(), &binding).map_err(|_| GateError::Store)?
            {
                return Ok(Some(NativeInterruptBinding {
                    intent_id,
                    request_key,
                    address: receipt.target,
                }));
            }
        }
        Ok(None)
    }
}
