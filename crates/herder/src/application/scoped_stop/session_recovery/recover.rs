//! Recovery attempt driver: session pages, eligibility, and the recover step.
use super::*;

impl SessionRecovery {
    pub fn new(
        authority: Arc<ScopedAuthority>,
        control: Arc<dyn RecoveryWorkspaceProbe>,
        policy: Arc<dyn FreshSessionGrantPolicy + Send + Sync>,
        waits: Arc<WaitAutomationApplication>,
        reconciler: Arc<dyn TaskReconciler>,
        profile: RecoveryProfile,
        discovery: RecoveryDiscovery,
    ) -> Self {
        if let Some(handoff) = &profile.legacy_handoff {
            handoff.bind_workspace_probe(control.clone());
        }
        Self {
            authority,
            control,
            policy,
            waits,
            reconciler,
            profile,
            discovery,
            scan: Arc::default(),
            age_gate: Arc::default(),
        }
    }

    pub(super) fn session_page(
        &self,
        principal: &PrincipalId,
        instance: &InstanceRef,
        after: &str,
        pending_only: bool,
    ) -> Result<Vec<SessionRef>, GateError> {
        let (_gate, writer) = self.authority.lock()?;
        let mut rows = writer
            .connection()
            .prepare(
                "SELECT b.session_ref FROM session_bindings b
             JOIN humanstop_sessions h ON h.session_ref = b.session_ref
             JOIN lineage l ON l.session_ref = b.session_ref
             WHERE b.node_ref=?1 AND b.instance_id=?2 AND h.authority_generation=?3
                AND l.creator_ref=?4 AND b.session_ref > ?5
                AND (NOT ?7 OR b.session_ref IN (
                    SELECT i.target FROM intents i LEFT JOIN humanstop_dispatches d ON d.intent_id=i.intent_id
                    WHERE i.principal=?4 AND i.request_key GLOB ?8
                    AND (i.state IN ('admitted','unknown') OR (i.state='dispatching' AND d.phase='handing_off'))))
             ORDER BY b.session_ref LIMIT ?6",
            )
            .map_err(|_| GateError::Store)?;
        rows.query_map(
            params![
                instance.node.0,
                instance.instance_id,
                self.authority.generation,
                principal.0,
                after,
                PAGE_SIZE,
                pending_only,
                format!("{}-recovery:*", self.control.harness())
            ],
            |row| row.get(0).map(SessionRef),
        )
        .map_err(|_| GateError::Store)?
        .collect::<Result<_, _>>()
        .map_err(|_| GateError::Store)
    }

    pub(super) fn grants(
        &self,
        principal: &PrincipalId,
        instance: &InstanceRef,
        session: &SessionRef,
    ) -> Option<Vec<Grant>> {
        Some(vec![
            self.policy
                .session_read_grant(principal, instance, session)
                .ok()??,
            self.policy
                .session_write_grant(principal, instance, session)
                .ok()??,
        ])
    }

    pub(super) fn eligible_boundary(
        &self,
        address: &SessionAddress,
    ) -> Result<Option<(Autostart, RecoveryBoundary)>, GateError> {
        let harness = self.control.harness();
        let settings = private_json::<Autostart>(
            &self
                .profile
                .autopilot_state_dir
                .join("session-autostart.json"),
        )
        .map_err(|_| GateError::Unavailable)?;
        if !settings.enabled(harness, &address.native_session_id) {
            return Ok(None);
        }
        let boundary = self
            .control
            .read_boundary(address)
            .map_err(|_| GateError::Unavailable)?;
        let window = self.age_gate.observe(&settings, now_ms());
        Ok(boundary
            .filter(|b| {
                !b.turn_id.trim().is_empty()
                    && !b.input_item_id.trim().is_empty()
                    && !self
                        .profile
                        .recovery_held(harness, &address.native_session_id)
                    && self.profile.owns_target(harness, address, b)
                    && self.profile.owns_ancestors(harness, address, b)
                    && settings.admits(harness, &address.native_session_id, b, window)
                    && !self.profile.automation_disarmed(harness, b)
            })
            .map(|b| (settings, b)))
    }

    pub(super) fn recover(
        &self,
        identity: &ConnectionIdentity,
        principal: &PrincipalId,
        session: &SessionRef,
    ) -> Result<bool, GateError> {
        let native = self.control.as_ref();
        let harness = native.harness();
        let instance = native.instance();
        observed_quota::clear(&self.authority, principal, instance, session);
        let Some(grants) = self.grants(principal, instance, session) else {
            return Ok(false);
        };
        let (address, scope) = self
            .authority
            .resolve_session(identity, &grants, session, instance)?;
        self.reconcile_pending(identity, &grants, principal, session)?;
        if self.waits.human_stop_active(identity, &address) {
            return Ok(false);
        }
        let observed_at = now_ms();
        let Some((settings, boundary)) = self.eligible_boundary(&address)? else {
            return Ok(false);
        };
        if boundary
            .ancestors
            .iter()
            .any(|ancestor| self.waits.human_stop_active(identity, &ancestor.address))
        {
            return Ok(false);
        }
        let quota_policy = quota_policy(&self.profile, harness);
        let now = utc_now().map_err(|_| GateError::Unavailable)?;
        let boundary_key = recovery_key(harness, &address, &boundary)?;
        let history = stages::RecoveryHistory::new(
            harness,
            principal,
            session,
            &address,
            &boundary_key,
            &boundary,
            native.receipt_id(&boundary),
        );
        let attempt = {
            let (_gate, mut writer) = self.authority.lock()?;
            let binding = ReceiptBinding {
                intent_id: "recovery-history",
                principal: &principal.0,
                target_ref: &session.0,
                request_key: "recovery-history",
                address: &address,
            };
            if !super::super::scope_identity_valid(
                writer.connection(),
                &binding,
                &scope,
                &self.authority.generation,
            )? {
                return Ok(false);
            }
            let attempt = history.next_attempt(writer.connection_mut(), &scope, &now)?;
            let sent = history.sent_at_ms(writer.connection())?;
            let now_ms = now_ms().ok_or(GateError::Unavailable)?;
            attempt.filter(|_| boundary.attempt_due(&sent, now_ms))
        };
        let Some(attempt) = attempt else {
            return Ok(false);
        };
        let (route, waiting) = profile::select_route_observed(
            &self.profile,
            &settings,
            &quota_policy,
            &address,
            &boundary,
            native,
            attempt.stage,
        );
        let Some(route) = route else {
            if waiting && !self.waits.human_stop_active(identity, &address)
                && let Some(at) = observed_at {
                observed_quota::record(&self.authority, principal, session, &address, &scope, &boundary, at);
            }
            return Ok(false);
        };
        if self.waits.human_stop_active(identity, &address) {
            return Ok(false);
        }
        let suffix = &attempt.suffix;
        let key = format!("{harness}-recovery:{suffix}");
        let intent_id = format!("{harness}-recovery-intent:{suffix}");
        let task = format!("{harness}-recovery-task:{suffix}");
        let binding = ReceiptBinding {
            intent_id: &intent_id,
            principal: &principal.0,
            target_ref: &session.0,
            request_key: &key,
            address: &address,
        };
        let plan = DispatchPlan {
            target: address.clone(),
            mode: native.mode(),
            expected_turn: None,
        };
        let message = if boundary.failure == RecoveryFailure::Overloaded {
            "Продолжай."
        } else {
            RECOVERY_MESSAGE
        };
        if !attempt.claimed {
            let Some(prepared) = self.authority.prepare(
                identity,
                &grants,
                &binding,
                &scope,
                &plan,
                message,
                &task,
                &now,
                RETAIN_UNTIL,
            )?
            else {
                return Ok(false);
            };
            if prepared != intent_id
                || !self
                    .authority
                    .claim(identity, &grants, &binding, &scope, &plan, message, &now)?
            {
                return Ok(false);
            }
        }
        let handoff = RecoveryHandoff {
            control: native,
            boundary,
            route,
            attempt,
            boundary_key,
            address: &address,
            now: &now,
            principal,
            session,
            settings_path: self
                .profile
                .autopilot_state_dir
                .join("session-autostart.json"),
            profile: &self.profile,
            age_gate: &self.age_gate,
        };
        let outcome = self.authority.handoff(
            identity, &grants, &binding, &scope, plan, message, &now, &handoff,
        )?;
        if matches!(
            outcome,
            DurableDispatch::Admitted(_)
                | DurableDispatch::TurnFailed {..}
                | DurableDispatch::Unknown
                | DurableDispatch::BrowserOutcomeUnknown(_)
        ) {
            self.reconciler
                .reconcile(identity.clone(), grants, task, Some(self.policy.clone()));
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn reconcile_pending(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        principal: &PrincipalId,
        session: &SessionRef,
    ) -> Result<(), GateError> {
        let task = {
            let (_gate, writer) = self.authority.lock()?;
            writer.connection().query_row(
                "SELECT i.task_id FROM intents i LEFT JOIN humanstop_dispatches d ON d.intent_id=i.intent_id
                 WHERE i.principal=?1 AND i.target=?2 AND i.request_key GLOB ?3
                   AND (i.state IN ('admitted','unknown') OR (i.state='dispatching' AND d.phase='handing_off'))
                 ORDER BY i.created_at DESC LIMIT 1",
                params![principal.0, session.0, format!("{}-recovery:*", self.control.harness())], |r| r.get::<_, String>(0),
            ).optional().map_err(|_| GateError::Store)?
        };
        if let Some(task) = task {
            self.reconciler.reconcile(
                identity.clone(),
                grants.to_vec(),
                task,
                Some(self.policy.clone()),
            );
        }
        Ok(())
    }
}
