//! Native handoff: recovery key, bounded submit permit, and the ScopedAuthority ancestor check.
use super::*;

pub(super) fn recovery_key(
    harness: &str,
    address: &SessionAddress,
    boundary: &RecoveryBoundary,
) -> Result<String, GateError> {
    let bytes = serde_json::to_vec(&(
        format!("{harness}-recovery-v1"),
        address,
        &boundary.turn_id,
        &boundary.input_item_id,
    ))
    .map_err(|_| GateError::Store)?;
    Ok(Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

pub(super) struct RecoveryHandoff<'a> {
    pub(super) control: &'a dyn RecoveryControl,
    pub(super) boundary: RecoveryBoundary,
    pub(super) route: RecoveryRoute,
    pub(super) attempt: RecoveryAttempt,
    pub(super) boundary_key: String,
    pub(super) address: &'a SessionAddress,
    pub(super) now: &'a str,
    pub(super) principal: &'a PrincipalId,
    pub(super) session: &'a SessionRef,
    pub(super) settings_path: PathBuf,
    pub(super) profile: &'a RecoveryProfile,
    pub(super) age_gate: &'a AgeGate,
}

impl BoundedNativeHandoff for RecoveryHandoff<'_> {
    fn permits_claim_locked(&self, writer: &crate::store::Writer) -> Result<bool, GateError> {
        let history = stages::RecoveryHistory::new(
            self.control.harness(),
            self.principal,
            self.session,
            self.address,
            &self.boundary_key,
            &self.boundary,
            self.control.receipt_id(&self.boundary),
        );
        history.matches_claim(writer.connection(), &self.attempt, self.now)
    }

    fn recovery_ancestors(&self) -> &[RecoveryAncestor] {
        &self.boundary.ancestors
    }

    /// The route may be another one than the turn had.
    fn session_place(&self, _: &SessionAddress) -> crate::application::scoped_stop::SessionPlace {
        let model = self.route.model.as_ref().map(|model| format!("{}/{model}", self.route.provider));
        crate::application::scoped_stop::SessionPlace { folder: Some(self.boundary.cwd.clone()), model }
    }

    fn requires_clear_waits(&self) -> bool {
        true
    }

    fn submit_bounded(
        &self,
        plan: DispatchPlan,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        let native = self.control;
        let harness = native.harness();
        // The adapter revalidates this native boundary under its control lock.
        // The permit rechecks scope and legacy state without a recursive RPC.
        let target_allowed = || {
            self.profile
                .owns_target(harness, &plan.target, &self.boundary)
                && !self
                    .profile
                    .recovery_held(harness, &plan.target.native_session_id)
        };
        if !target_allowed()
            || !self
                .profile
                .owns_ancestors(harness, &plan.target, &self.boundary)
        {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "Native recovery ownership or legacy hold changed".into(),
            });
        }
        let current = private_json::<Autostart>(&self.settings_path)
            .ok()
            .map(|settings| (settings, quota_policy(self.profile, harness)))
            .filter(|(settings, _)| {
                let window = self.age_gate.observe(settings, now_ms());
                settings.admits(harness, &plan.target.native_session_id, &self.boundary, window)
            })
            .and_then(|(settings, policy)| {
                select_route(
                    self.profile,
                    &settings,
                    &policy,
                    &plan.target,
                    &self.boundary,
                    native,
                    self.attempt.stage,
                )
            });
        let reserve = 0;
        if current.as_ref() != Some(&self.route) {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "Native recovery policy or quota changed before admission".into(),
            });
        };
        let overload = self.boundary.failure == RecoveryFailure::Overloaded;
        let router = (!overload)
            .then(|| {
                self.profile.router(
                    &self.route.provider,
                    self.route.model.as_deref(),
                    &self.boundary.cwd,
                )
            })
            .flatten();
        let saved_quota = (!overload)
            .then(|| {
                self.profile.quota(
                    native,
                    &self.boundary.provider,
                    self.boundary.model.as_deref(),
                    &self.boundary.cwd,
                    reserve,
                )
            })
            .flatten();
        let credential = router.and_then(|_| {
            native.credential(
                &self.route.provider,
                self.route.model.as_deref()?,
                &self.boundary.cwd,
            )
        });
        let disarm_held = || self.profile.automation_disarmed(harness, &self.boundary);
        let still_available = || {
            let bound = router
                .zip(credential.as_ref())
                .zip(self.route.model.as_deref())
                .and_then(|((router, credential), model)| {
                    if credential.endpoint != router.endpoint {
                        return None;
                    }
                    recovery_omniroute::bound_quota(
                        &router.database,
                        &credential.sha256,
                        &router.upstream_provider,
                        &router.account,
                        model,
                        reserve,
                        chrono::DateTime::<chrono::Utc>::from(SystemTime::now()),
                    )
                });
            let switching = self.route.provider != self.boundary.provider
                || self.route.model != self.boundary.model;
            (!switching || bound.is_some())
                && bound.and_then(|q| q.available) != Some(false)
                && target_allowed()
                && !disarm_held()
        };
        let quota_proof = credential.as_ref().map(|credential| RecoveryQuotaProof {
            credential,
            still_available: &still_available,
        });
        let still_allowed = || {
            target_allowed()
                && (router.is_none()
                    || self.attempt.stage != RecoveryStage::Fallback
                    || still_available())
                && private_json::<Autostart>(&self.settings_path)
                    .ok()
                    .is_some_and(|settings| {
                        let (wait, _) =
                            settings.quota_options(harness, &plan.target.native_session_id);
                        let saved_route = RecoveryRoute {
                            provider: self.boundary.provider.clone(),
                            model: self.boundary.model.clone(),
                        };
                        let alternate = self.route != saved_route;
                        let window = self.age_gate.observe(&settings, now_ms());
                        settings.admits(harness, &plan.target.native_session_id, &self.boundary, window)
                            && (alternate
                                || self.boundary.failure != RecoveryFailure::Quota
                                || wait
                                || saved_quota.is_none())
                    })
                && !disarm_held()
        };
        if disarm_held() {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "Owner automation disarm holds native recovery".into(),
            });
        }
        native.submit(
            &plan.target,
            &self.boundary,
            &self.route,
            RecoveryPermit {
                reserve,
                quota_proof,
                still_allowed: &still_allowed,
            },
            message,
            key,
        )
    }
}

impl ScopedAuthority {
    // Called under the same target gate that serializes native admission and
    // owner stops. Parent bindings can be revoked between discovery and submit.
    pub(in crate::application::scoped_stop) fn recovery_ancestors_held(
        &self,
        writer: &crate::store::Writer,
        child: &ReceiptBinding<'_>,
        ancestors: &[RecoveryAncestor],
    ) -> Result<bool, GateError> {
        let db = writer.connection();
        for ancestor in ancestors {
            let address = &ancestor.address;
            if address.instance != child.address.instance {
                return Ok(true);
            }
            let mut stmt = db.prepare(
                "SELECT b.session_ref, s.scope_generation FROM session_bindings b
                 LEFT JOIN humanstop_sessions s ON s.session_ref=b.session_ref AND s.authority_generation=?4
                 WHERE b.node_ref=?1 AND b.instance_id=?2 AND b.native_session_id=?3 LIMIT 2",
            ).map_err(|_| GateError::Store)?;
            let rows = stmt
                .query_map(
                    params![
                        address.instance.node.0,
                        address.instance.instance_id,
                        address.native_session_id,
                        self.generation
                    ],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
                )
                .map_err(|_| GateError::Store)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| GateError::Store)?;
            let [(session, Some(generation))] = rows.as_slice() else {
                return Ok(true);
            };
            let binding = ReceiptBinding {
                target_ref: session,
                address,
                ..*child
            };
            if !super::super::scope_allowed(db, &binding, generation, &self.generation)?
                || self
                    .migration_for_address(db, address, child.request_key)?
                    .blocked
                || !WaitAutomationApplication::blocking_rules_locked(
                    writer,
                    child.principal,
                    session,
                    &address.instance,
                )
                .map_err(|_| GateError::Store)?
                .is_empty()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
