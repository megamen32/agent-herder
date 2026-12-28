use super::*;

impl Bridge {
    pub(crate) fn busy(
        &self,
        mapping: &ProjectMapping,
        current: Option<&ResourceClaim>,
        now: u64,
    ) -> Result<Value> {
        let lease = current
            .and_then(|c| self.lease(mapping, c).ok())
            .unwrap_or(Value::Null);
        let generic = lease.is_null();
        Ok(json!({"acquired":false,"lease":lease,
            "remainingSeconds":current.map(|c|remaining_seconds(c,now)).transpose()?.unwrap_or(0),
            "canonicalBusy":generic,"currentClaim":if generic {current.map(public_claim).unwrap_or(Value::Null)}else{Value::Null}}))
    }
    pub(crate) fn begin_guard(&mut self, mapping: ProjectMapping, request: &BridgeRequest) -> Result<Value> {
        if self.execution_lock_held(&mapping)? {
            return Err(BridgeError("resource_busy"));
        }
        let (current, purpose) = self.verify(&mapping, request, true)?;
        self.require_live_owner_process(&purpose.owner)?;
        let lock = TargetExecutionLock::try_acquire(&self.authority, &mapping.resource_ref, AUTH)
            .map_err(claim_error)?;
        lock.verify_owned_claim(
            &self.authority,
            AUTH,
            &current.claim_id,
            &self.config.principal_ref,
            mapping.revision,
        )
        .map_err(claim_error)?;
        if claim::read_execution_binding(&self.authority, &mapping.resource_ref, AUTH)
            .map_err(unavailable)?
            .is_some_and(|b| b.resolved_receipt.is_none())
        {
            return Err(BridgeError("resource_busy"));
        }
        let guard_id = format!("guard-{}", hex(&random_bytes::<16>().map_err(unavailable)?));
        let evidence_dir = self.resource_dir(&mapping)?.join("compat-guards");
        create_private_directory(&evidence_dir).map_err(unavailable)?;
        let evidence = GuardEvidence {
            version: 1,
            guard_id: guard_id.clone(),
            execution_ref: format!("release-{guard_id}"),
            resource_ref: mapping.resource_ref.clone(),
            claim_id: current.claim_id.clone(),
            principal_ref: self.config.principal_ref.clone(),
            revision: mapping.revision,
            fence: purpose.fence,
            started_at_seconds: claim::now_seconds().map_err(unavailable)?,
            finished_at_seconds: None,
        };
        atomic_json(
            &evidence_dir.join(format!("{guard_id}.intent.json")),
            &evidence,
        )
        .map_err(unavailable)?;
        claim::bind_execution(
            &self.authority,
            &mapping.resource_ref,
            AUTH,
            &current.claim_id,
            &self.config.principal_ref,
            mapping.revision,
            &evidence.execution_ref,
        )
        .map_err(claim_error)?;
        let reply =
            json!({"guarded":true,"guardId":guard_id,"lease":self.lease(&mapping,&current)?});
        self.guard = Some(HeldGuard {
            lock,
            mapping,
            claim_id: current.claim_id,
            purpose,
            evidence,
            evidence_dir,
        });
        Ok(reply)
    }
    pub(crate) fn guard_request(&mut self, request: BridgeRequest) -> Result<Value> {
        if request.project.is_some()
            || request.owner.is_some()
            || request.token.is_some()
            || request.fence.is_some()
            || request.deployment_target.is_some()
            || request.ttl_seconds.is_some()
            || !matches!(request.action, BridgeAction::Check | BridgeAction::Finished)
            || (request.action == BridgeAction::Finished && request.cleanup)
        {
            return Err(invalid());
        }
        let guard = self.guard.as_ref().ok_or_else(invalid)?;
        self.validate_revision(&guard.mapping)?;
        let current = if request.cleanup || request.action == BridgeAction::Finished {
            // This exact proof was admitted live and the execution lock has
            // never been released. Cleanup cannot create or revive a guard.
            claim::read_by_claim_id(
                &self.authority,
                &guard.mapping.resource_ref,
                AUTH,
                &guard.claim_id,
            )
            .map_err(claim_error)?
            .ok_or_else(proof_error)?
        } else {
            guard
                .lock
                .verify_owned_claim(
                    &self.authority,
                    AUTH,
                    &guard.claim_id,
                    &self.config.principal_ref,
                    guard.mapping.revision,
                )
                .map_err(claim_error)?
        };
        let purpose = self.purpose(&current)?;
        if purpose.owner != guard.purpose.owner
            || purpose.fence != guard.purpose.fence
            || purpose.revision != guard.mapping.revision
            || purpose.deployment_target != guard.mapping.deployment_target
        {
            return Err(proof_error());
        }
        let binding =
            claim::read_execution_binding(&self.authority, &guard.mapping.resource_ref, AUTH)
                .map_err(unavailable)?
                .ok_or_else(proof_error)?;
        validate_binding(&binding, guard)?;
        if request.action == BridgeAction::Check {
            if binding.resolved_receipt.is_some() {
                return Err(proof_error());
            }
            return self.lease(&guard.mapping, &current);
        }
        let path = guard
            .evidence_dir
            .join(format!("{}.receipt.json", guard.evidence.guard_id));
        let terminal = match read_private::<GuardEvidence>(&path, false) {
            Ok(v) => {
                let mut expected = guard.evidence.clone();
                expected.finished_at_seconds = v.finished_at_seconds;
                if v != expected || v.finished_at_seconds.is_none() {
                    return Err(proof_error());
                }
                v
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mut v = guard.evidence.clone();
                v.finished_at_seconds = Some(claim::now_seconds().map_err(unavailable)?);
                atomic_json(&path, &v).map_err(unavailable)?;
                v
            }
            Err(e) => return Err(unavailable(e)),
        };
        let digest = hex(&Sha256::digest(
            serde_json::to_vec(&terminal).map_err(|_| config_error())?,
        ));
        let receipt_ref = format!("{}:{digest}", terminal.execution_ref);
        claim::clear_execution_binding(
            &self.authority,
            &guard.mapping.resource_ref,
            AUTH,
            &guard.claim_id,
            &self.config.principal_ref,
            &terminal.execution_ref,
            &receipt_ref,
        )
        .map_err(claim_error)?;
        let result = json!({"finished":true,"guardId":terminal.guard_id,"receiptRef":receipt_ref});
        self.guard.take(); // Drops only the OS lock after durable reconciliation.
        Ok(result)
    }
}
