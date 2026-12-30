//! Prepare, claim and handoff of a scoped delivery intent.
use super::*;

impl ScopedAuthority {
    /// Atomically prepare an intent only after exact scoped identity and hold
    /// checks. The subsequent claim and handoff each independently recheck.
    pub fn prepare(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        b: &ReceiptBinding<'_>,
        scope_generation: &str,
        plan: &DispatchPlan,
        message: &str,
        task_id: &str,
        now: &str,
        retain_until: &str,
    ) -> Result<Option<String>, GateError> {
        self.prepare_with_sender(
            identity,
            grants,
            b,
            scope_generation,
            plan,
            message,
            task_id,
            now,
            retain_until,
            None,
        )
    }
    pub fn prepare_with_sender<'a>(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        b: &ReceiptBinding<'_>,
        scope_generation: &str,
        plan: &DispatchPlan,
        message: impl Into<SendPayload<'a>>,
        task_id: &str,
        now: &str,
        retain_until: &str,
        sender: Option<&crate::mcp::catalog::DeliveryPeer>,
    ) -> Result<Option<String>, GateError> {
        use crate::store::intents::{NewIntent, PrepareResult};
        authorize_session(identity, grants, b)?;
        let (_gate, mut writer) = self.lock_bounded(Self::ADMISSION_WAIT)?;
        writer.without_waiting().map_err(|_| GateError::Store)?;
        if plan.target != *b.address
            || !scope_allowed(writer.connection(), b, scope_generation, &self.generation)?
        {
            return Ok(None);
        }
        let payload = dispatch_payload_binding_with_sender(plan, message, sender);
        match writer
            .prepare_intent(&NewIntent {
                intent_id: b.intent_id,
                task_id,
                principal: b.principal,
                target: b.target_ref,
                request_key: b.request_key,
                payload_hash: &payload,
                now,
                retain_until,
            })
            .map_err(|_| GateError::Store)?
        {
            PrepareResult::Created { intent_id, .. }
            | PrepareResult::Existing { intent_id, .. } => Ok(Some(intent_id)),
            PrepareResult::Conflict { .. } => Err(GateError::Invalid),
        }
    }
    /// Claim and stop are serialized by SQLite; handoff takes the OS gate and
    /// rechecks every scope again after claim. The target comes from Writer.
    pub fn claim(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        b: &ReceiptBinding<'_>,
        generation: &str,
        plan: &DispatchPlan,
        message: &str,
        now: &str,
    ) -> Result<bool, GateError> {
        self.claim_with_sender(identity, grants, b, generation, plan, message, now, None)
    }
    pub fn claim_with_sender<'a>(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        b: &ReceiptBinding<'_>,
        generation: &str,
        plan: &DispatchPlan,
        message: impl Into<SendPayload<'a>>,
        now: &str,
        sender: Option<&crate::mcp::catalog::DeliveryPeer>,
    ) -> Result<bool, GateError> {
        authorize_session(identity, grants, b)?;
        let (_gate, mut writer) = self.lock_bounded(Self::CONTENTION_WAIT)?;
        writer.without_waiting().map_err(|_| GateError::Store)?;
        let tx = writer
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| GateError::Store)?;
        if !scope_allowed(&tx, b, generation, &self.generation)? || plan.target != *b.address {
            return Ok(false);
        }
        let mut n = tx.execute("UPDATE intents SET state='dispatching',updated_at=?6 WHERE intent_id=?1 AND principal=?2 AND target=?3 AND request_key=?4 AND payload_hash=?5 AND state='prepared' AND native_receipt IS NULL", params![b.intent_id,b.principal,b.target_ref,b.request_key,dispatch_payload_binding_with_sender(plan,message,sender),now]).map_err(|_|GateError::Store)?;
        if n == 0 {
            // A not_claimed refusal is a documented repeatable one (the attempt
            // never reached the native call), but it leaves the intent in
            // 'dispatching', from which the simple prepared->dispatching claim
            // can never run again: the same key then answers not_claimed
            // forever. Reclaim it while no dispatcher is live and no receipt
            // exists; a handing_off row keeps the native call protected, and
            // claims of rotated scopes are dead, so they retire here.
            n = tx.execute("UPDATE intents SET state='dispatching',updated_at=?6 WHERE intent_id=?1 AND principal=?2 AND target=?3 AND request_key=?4 AND payload_hash=?5 AND state='dispatching' AND native_receipt IS NULL AND NOT EXISTS(SELECT 1 FROM humanstop_dispatches d WHERE d.intent_id=?1 AND (d.phase='handing_off' OR (d.phase='claimed' AND d.scope_generation=?7)))", params![b.intent_id,b.principal,b.target_ref,b.request_key,dispatch_payload_binding_with_sender(plan,message,sender),now,generation]).map_err(|_|GateError::Store)?;
            if n == 1 {
                tx.execute("UPDATE humanstop_dispatches SET phase='stopped',updated_at=?2 WHERE intent_id=?1 AND phase='claimed'",params![b.intent_id,now]).map_err(|_|GateError::Store)?;
            }
        }
        if n == 1 {
            tx.execute("INSERT INTO humanstop_dispatches(intent_id,scope_generation,phase,updated_at) VALUES (?1,?2,'claimed',?3)",params![b.intent_id,generation,now]).map_err(|_|GateError::Store)?;
        }
        tx.commit().map_err(|_| GateError::Store)?;
        Ok(n == 1)
    }
    /// Caller must already hold exact session-write ACL. No SQLite transaction
    /// remains open during the bounded native operation; the gate remains held.
    pub fn handoff<C: BoundedNativeHandoff>(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        b: &ReceiptBinding<'_>,
        generation: &str,
        plan: DispatchPlan,
        message: &str,
        now: &str,
        control: &C,
    ) -> Result<DurableDispatch, GateError> {
        self.handoff_with_sender(
            identity, grants, b, generation, plan, message, now, None, control,
        )
    }
    pub fn handoff_with_sender<'a, C: BoundedNativeHandoff>(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        b: &ReceiptBinding<'_>,
        generation: &str,
        plan: DispatchPlan,
        message: impl Into<SendPayload<'a>>,
        now: &str,
        sender: Option<&crate::mcp::catalog::DeliveryPeer>,
        control: &C,
    ) -> Result<DurableDispatch, GateError> {
        let message = message.into();
        authorize_session(identity, grants, b)?;
        let (_gate, mut writer) = self.lock_bounded(Self::CONTENTION_WAIT)?;
        writer.without_waiting().map_err(|_| GateError::Store)?;
        let pending_wait = (control.requires_clear_waits()
            || mcp_stop::stall::registered(
                writer.connection(),
                b.principal,
                b.target_ref,
                b.request_key,
            )?)
            && !wait_automation::WaitAutomationApplication::blocking_rules_locked(
                &writer,
                b.principal,
                b.target_ref,
                &b.address.instance,
            )
            .map_err(|_| GateError::Store)?
            .is_empty();
        let ancestor_held =
            self.recovery_ancestors_held(&writer, b, control.recovery_ancestors())?;
        let claim_current = control.permits_claim_locked(&writer)?;
        {
            let tx = writer
                .connection_mut()
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| GateError::Store)?;
            let valid_intent: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM intents WHERE intent_id=?1 AND principal=?2 AND target=?3 AND request_key=?4 AND payload_hash=?5 AND state='dispatching' AND native_receipt IS NULL)", params![b.intent_id,b.principal,b.target_ref,b.request_key,dispatch_payload_binding_with_sender(&plan,message,sender)], |r|r.get(0)).map_err(|_|GateError::Store)?;
            if !valid_intent || plan.target != *b.address {
                return Ok(DurableDispatch::NotClaimed);
            }
            let claimed: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM humanstop_dispatches WHERE intent_id=?1 AND scope_generation=?2 AND phase='claimed')",params![b.intent_id,generation],|r|r.get(0)).map_err(|_|GateError::Store)?;
            if !claimed {
                return Ok(DurableDispatch::NotClaimed);
            }
            if !scope_identity_valid(&tx, b, generation, &self.generation)? {
                tx.execute("UPDATE intents SET state='unknown',updated_at=?2 WHERE intent_id=?1 AND state='dispatching'", params![b.intent_id,now]).map_err(|_|GateError::Store)?;
                tx.commit().map_err(|_| GateError::Store)?;
                return Ok(DurableDispatch::Unknown);
            }
            let mut migration = self.migration_for_address(&tx, b.address, b.request_key)?;
            // Derived wake/create keys never erase the original reserved key.
            // Resolve trusted lineage from this same authority transaction.
            if !migration.blocked {
                let origins = [
                    process_automation::migration_origin_key(
                        &tx,
                        b.principal,
                        b.target_ref,
                        b.request_key,
                    )?,
                    wait_automation::migration_origin_key(
                        &tx,
                        b.principal,
                        b.target_ref,
                        b.request_key,
                        b.address,
                    )?,
                    create_prompt::migration_origin_key(&tx, b)?,
                ];
                for key in origins.into_iter().flatten() {
                    let decision = self.migration_for_address(&tx, b.address, &key)?;
                    if decision.blocked {
                        migration = decision;
                        break;
                    }
                }
            }
            if migration.blocked {
                tx.execute("UPDATE intents SET state='rejected',updated_at=?2 WHERE intent_id=?1 AND state='dispatching'", params![b.intent_id,now]).map_err(|_|GateError::Store)?;
                tx.execute("UPDATE humanstop_dispatches SET phase='stopped',updated_at=?2 WHERE intent_id=?1 AND phase='claimed'",params![b.intent_id,now]).map_err(|_|GateError::Store)?;
                let result = serde_json::json!({"outcome":"migration_quarantined","native_submit":"definitely_not_sent","reason":migration.reason,"record_refs":migration.record_refs}).to_string();
                tx.execute("UPDATE tasks SET result_json=?2,updated_at=?3 WHERE task_id=(SELECT task_id FROM intents WHERE intent_id=?1)", params![b.intent_id,result,now]).map_err(|_|GateError::Store)?;
                tx.commit().map_err(|_| GateError::Store)?;
                return Ok(DurableDispatch::StoppedBeforeHandoff);
            }
            if !claim_current || pending_wait || ancestor_held || scope_held(&tx, b)? {
                tx.execute("UPDATE intents SET state='rejected',updated_at=?2 WHERE intent_id=?1 AND state='dispatching'", params![b.intent_id,now]).map_err(|_|GateError::Store)?;
                tx.execute("UPDATE humanstop_dispatches SET phase='stopped',updated_at=?2 WHERE intent_id=?1 AND phase='claimed'",params![b.intent_id,now]).map_err(|_|GateError::Store)?;
                let result = if !claim_current {
                    r#"{"outcome":"rejected","native_submit":"definitely_not_sent","reason":"semantic decision changed before handoff"}"#
                } else if pending_wait {
                    r#"{"outcome":"waiting_before_handoff","native_submit":"definitely_not_sent"}"#
                } else {
                    r#"{"outcome":"stopped_before_handoff","native_submit":"definitely_not_sent"}"#
                };
                tx.execute("UPDATE tasks SET result_json=?2,updated_at=?3 WHERE task_id=(SELECT task_id FROM intents WHERE intent_id=?1)", params![b.intent_id,result,now]).map_err(|_|GateError::Store)?;
                tx.commit().map_err(|_| GateError::Store)?;
                return Ok(DurableDispatch::StoppedBeforeHandoff);
            }
            if scope_unsettled(&tx, b)? {
                tx.execute("UPDATE intents SET state='unknown',updated_at=?2 WHERE intent_id=?1 AND state='dispatching'", params![b.intent_id,now]).map_err(|_|GateError::Store)?;
                tx.commit().map_err(|_| GateError::Store)?;
                return Ok(DurableDispatch::Unknown);
            }
            let begun = tx.execute("UPDATE humanstop_dispatches SET phase='handing_off',updated_at=?2 WHERE intent_id=?1 AND phase='claimed'",params![b.intent_id,now]).map_err(|_|GateError::Store)?;
            if begun != 1 {
                return Ok(DurableDispatch::NotClaimed);
            }
            tx.commit().map_err(|_| GateError::Store)?;
        }
        let effective_mode = plan.mode;
        // The durable 'handing_off' row is committed above. Release the
        // canonical gate for the bounded native call: an unrelated session is
        // no longer serialized behind this adapter, and a stop arriving during
        // the call still sees the in-flight intent and demands reconciliation.
        let codex = control.codex_turn_settings();
        drop(writer);
        drop(_gate);
        // The intent, and every commit before it, is on the disk before the
        // message leaves: a power cut then finds an unknown outcome, not a free
        // key. A disk that fails must not keep the message back.
        if let Err(error) = crate::store::durability::reach_disk(&self.db) {
            crate::application::log_queue::line(format!("authority operation=reach_disk error={error}"));
        }
        let refused = self.account_refusal(
            &plan.target.instance,
            message.settings.and_then(|settings| settings.model.as_deref()),
            || control.session_place(&plan.target),
        );
        let (decision, outcome) = if let Some(reason) = refused {
            (None, Err(SubmitError::DefinitelyNotSent { reason }))
        } else if codex {
            match codex_settings::decide(control, &plan.target, message) {
                Ok(decision) => {
                    let mut payload = message;
                    payload.decision = Some(&decision.settings);
                    let outcome = control.submit_bounded_payload(
                        plan,
                        payload,
                        &RequestKey(b.request_key.into()),
                    );
                    (Some(decision), outcome)
                }
                Err(error) => (None, Err(error)),
            }
        } else {
            (
                None,
                control.submit_bounded_payload(plan, message, &RequestKey(b.request_key.into())),
            )
        };
        let (outcome, error_warning) = match outcome {
            Err(error) => {
                let (error, warning) = error.into_warning();
                (Err(error), warning)
            }
            ok => (ok, None),
        };
        // Re-acquire the gate to record the outcome durably. The intent state
        // guards below make a concurrent stop authoritative.
        let (_gate, mut writer) = self.lock_bounded(Self::CONTENTION_WAIT)?;
        writer.without_waiting().map_err(|_| GateError::Store)?;
        if let Some(decision) = &decision {
            codex_settings::save_decision(&writer, b, decision, now)?;
        }
        codex_settings::record_delivery_mode(&writer, b.intent_id, effective_mode, now)?;
        if let Err(SubmitError::TurnFailed {receipt,reason}) = &outcome {
            return super::turn_failed::settle(&mut writer, b, generation, &self.generation, receipt.as_ref(), reason, now, sender);
        }
        if let Err(SubmitError::DefinitelyNotSent { reason }) = &outcome {
            let reason = crate::error::delivery_refusal_reason(reason, message.text);
            let mut diagnostic = serde_json::json!({"outcome": "rejected", "native_submit": "definitely_not_sent", "reason": reason, "reason_sanitized": true});
            if let Some(warning) = &error_warning { diagnostic["native_warning"] = warning.clone(); }
            let diagnostic = diagnostic.to_string();
            let tx = writer
                .connection_mut()
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| GateError::Store)?;
            let intent = tx.execute("UPDATE intents SET state='rejected',updated_at=?2 WHERE intent_id=?1 AND state='dispatching' AND native_receipt IS NULL", params![b.intent_id,now]).map_err(|_| GateError::Store)?;
            let phase = tx.execute("UPDATE humanstop_dispatches SET phase='finished',updated_at=?2 WHERE intent_id=?1 AND phase='handing_off'", params![b.intent_id,now]).map_err(|_| GateError::Store)?;
            let task = tx.execute("UPDATE tasks SET result_json=?2,updated_at=?3 WHERE task_id=(SELECT task_id FROM intents WHERE intent_id=?1)",params![b.intent_id,diagnostic,now]).map_err(|_| GateError::Store)?;
            if (intent, phase, task) != (1, 1, 1) {
                return Err(GateError::Store);
            }
            tx.commit().map_err(|_| GateError::Store)?;
            return Ok(DurableDispatch::DefinitelyNotSent(
                reason,
            ));
        }
        if let Err(SubmitError::BrowserOutcomeUnknown(diagnostic)) = &outcome {
            let raw = serde_json::json!({"browser_diagnostic": diagnostic}).to_string();
            let tx = writer
                .connection_mut()
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| GateError::Store)?;
            let intent = tx.execute("UPDATE intents SET state='unknown',updated_at=?2 WHERE intent_id=?1 AND state='dispatching' AND native_receipt IS NULL", params![b.intent_id,now]).map_err(|_| GateError::Store)?;
            let phase = tx.execute("UPDATE humanstop_dispatches SET phase='finished',updated_at=?2 WHERE intent_id=?1 AND phase='handing_off'",params![b.intent_id,now]).map_err(|_| GateError::Store)?;
            let task = tx.execute("UPDATE tasks SET result_json=?2,updated_at=?3 WHERE task_id=(SELECT task_id FROM intents WHERE intent_id=?1) AND status<>'completed'",params![b.intent_id,raw,now]).map_err(|_| GateError::Store)?;
            if (intent, phase, task) != (1, 1, 1) {
                return Err(GateError::Store);
            }
            tx.commit().map_err(|_| GateError::Store)?;
            return Ok(DurableDispatch::BrowserOutcomeUnknown(*diagnostic));
        }
        let (receipt, warning) = match outcome {
            Ok(admission)
                if admission.receipt.target == *b.address
                    && !admission.receipt.native_id.is_empty() =>
            {
                (Some(admission.receipt), admission.warning)
            }
            _ => (None, None),
        };
        if let Some(receipt) = receipt {
            let stored =
                store_native_receipt_with_sender(writer.connection_mut(), b, &receipt, now, sender)
                    .map_err(|_| GateError::Store)?;
            if matches!(stored, StoreReceipt::Stored | StoreReceipt::AlreadyStored) {
                let n=writer.connection().execute("UPDATE intents SET state='admitted',updated_at=?2 WHERE intent_id=?1 AND state='dispatching' AND native_receipt IS NOT NULL", params![b.intent_id,now]).map_err(|_|GateError::Store)?;
                if n == 1 {
                    writer.connection().execute("UPDATE humanstop_dispatches SET phase='finished',updated_at=?2 WHERE intent_id=?1 AND phase='handing_off'",params![b.intent_id,now]).map_err(|_|GateError::Store)?;
                    if let Some(warning) = warning {
                        let _ = writer.connection().execute("UPDATE tasks SET result_json=?2 WHERE task_id=(SELECT task_id FROM intents WHERE intent_id=?1) AND status<>'completed'",params![b.intent_id,serde_json::json!({"native_warning":warning}).to_string()]);
                    }
                    return Ok(DurableDispatch::Admitted(receipt));
                }
            }
        }
        writer.connection().execute("UPDATE intents SET state='unknown',updated_at=?2 WHERE intent_id=?1 AND state='dispatching'", params![b.intent_id,now]).map_err(|_|GateError::Store)?;
        writer.connection().execute("UPDATE humanstop_dispatches SET phase='finished',updated_at=?2 WHERE intent_id=?1 AND phase='handing_off'",params![b.intent_id,now]).map_err(|_|GateError::Store)?;
        if let Some(warning) = error_warning {
            let _ = writer.connection().execute("UPDATE tasks SET result_json=json_set(CASE WHEN json_type(result_json)='object' THEN result_json ELSE '{}' END,'$.native_warning',json(?2)) WHERE task_id=(SELECT task_id FROM intents WHERE intent_id=?1) AND status<>'completed'",params![b.intent_id,warning.to_string()]);
        }
        Ok(DurableDispatch::Unknown)
    }
}
