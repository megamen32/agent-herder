use super::*;

impl Bridge {
    pub(crate) fn mapping<'a>(&'a self, request: &BridgeRequest) -> Result<&'a ProjectMapping> {
        let project = request.project.as_ref().ok_or_else(invalid)?;
        if !project.is_absolute() {
            return Err(invalid());
        }
        let identity = match project.canonicalize() {
            Ok(p) => p,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                project_identity(project, false).map_err(|_| BridgeError("project_unmapped"))?;
                project.clone()
            }
            Err(_) => return Err(BridgeError("project_unmapped")),
        };
        let mut routes = self
            .config
            .mappings
            .iter()
            .filter(|m| m.project == identity);
        let mut probe = routes.clone();
        let first = probe.next().ok_or(BridgeError("project_unmapped"))?;
        if let Some(target) = &request.deployment_target {
            let actual = validate_target(target, false)?;
            return routes
                .find(|m| m.deployment_target.as_ref() == Some(&actual))
                .ok_or_else(proof_error);
        }
        if probe.next().is_none() {
            return Ok(first);
        }
        routes
            .find(|m| m.default_for_project == Some(true))
            .ok_or(BridgeError("deployment_target_required"))
    }
    pub(crate) fn validate_revision(&self, mapping: &ProjectMapping) -> Result<()> {
        let descriptor =
            resource::get(&self.authority, &mapping.resource_ref, AUTH).map_err(unavailable)?;
        if descriptor.revision != mapping.revision {
            return Err(BridgeError("revision_mismatch"));
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    pub(crate) fn validate_target_request(
        &self,
        mapping: &ProjectMapping,
        target: Option<&DeploymentTarget>,
    ) -> Result<()> {
        if let Some(target) = target {
            let actual = validate_target(target, false)?;
            if mapping.deployment_target.as_ref() != Some(&actual) {
                return Err(proof_error());
            }
        }
        Ok(())
    }
    pub(crate) fn purpose(&self, current: &ResourceClaim) -> Result<CompatPurpose> {
        let purpose: CompatPurpose =
            serde_json::from_str(&current.purpose).map_err(|_| proof_error())?;
        if purpose.schema != "herder.project-release.v1"
            || purpose.seal_id != self.config.seal_id
            || current.principal_ref != self.config.principal_ref
            || purpose.fence == 0
            || purpose.fence > MAX_FENCE
        {
            return Err(proof_error());
        }
        purpose.owner.validate().map_err(|_| proof_error())?;
        Ok(purpose)
    }
    pub(crate) fn verify(
        &self,
        mapping: &ProjectMapping,
        request: &BridgeRequest,
        live: bool,
    ) -> Result<(ResourceClaim, CompatPurpose)> {
        let owner = request.owner.as_ref().ok_or_else(invalid)?;
        owner.validate()?;
        let token = request.token.as_deref().ok_or_else(invalid)?;
        let nonce = token_claim_id(token)?;
        if peer_intent_exists(&self.peer_dirs(mapping)?, &format!("{nonce}.json"))? {
            return Err(proof_error());
        }
        let fence = request
            .fence
            .filter(|v| *v > 0 && *v <= MAX_FENCE)
            .ok_or_else(invalid)?;
        let current = if live {
            claim::read_live_by_claim_id(&self.authority, &mapping.resource_ref, AUTH, &nonce)
        } else {
            claim::read_by_claim_id(&self.authority, &mapping.resource_ref, AUTH, &nonce)
        }
        .map_err(claim_error)?
        .ok_or_else(proof_error)?;
        let purpose = self.purpose(&current)?;
        if purpose.owner != *owner
            || purpose.fence != fence
            || purpose.revision != mapping.revision
            || purpose.deployment_target != mapping.deployment_target
        {
            return Err(proof_error());
        }
        Ok((current, purpose))
    }
    pub(crate) fn lease(&self, mapping: &ProjectMapping, current: &ResourceClaim) -> Result<Value> {
        let purpose = self.purpose(current)?;
        if purpose.deployment_target != mapping.deployment_target
            || purpose.revision != mapping.revision
        {
            return Err(proof_error());
        }
        let acquired = claim::parse_expiry_seconds(&current.acquired_at).map_err(unavailable)?;
        let expiry = current
            .expires_at
            .as_deref()
            .ok_or_else(proof_error)
            .and_then(|v| claim::parse_expiry_seconds(v).map_err(unavailable))?;
        let mut lease = json!({"project":mapping.project,"owner":purpose.owner,"fence":purpose.fence,
            "acquiredAt":acquired.checked_mul(1000).ok_or_else(invalid)?,
            "expiresAt":expiry.checked_mul(1000).ok_or_else(invalid)?});
        if let Some(target) = &purpose.deployment_target {
            lease["deploymentTarget"] = json!(target)
        }
        Ok(lease)
    }
    pub(crate) fn resource_dir(&self, mapping: &ProjectMapping) -> Result<PathBuf> {
        let (dir, _) = self
            .authority
            .read_local_resource_marker(&mapping.resource_ref, AUTH)
            .map_err(unavailable)?;
        canonical_directory(&dir).map_err(unavailable)?;
        Ok(dir)
    }
    pub(crate) fn counter(&self, mapping: &ProjectMapping, dir: &Path) -> Result<FenceCounter> {
        let seed = self
            .config
            .mappings
            .iter()
            .filter(|m| m.resource_ref == mapping.resource_ref)
            .map(|m| m.previous_fence + 1)
            .max()
            .ok_or_else(config_error)?;
        let mut counter = match read_private::<FenceCounter>(&dir.join("compat-fence.json"), false)
        {
            Ok(v) => v,
            Err(e) if e.kind() == io::ErrorKind::NotFound => FenceCounter {
                version: 1,
                resource_ref: mapping.resource_ref.clone(),
                next_fence: seed,
            },
            Err(e) => return Err(unavailable(e)),
        };
        if counter.version != 1
            || counter.resource_ref != mapping.resource_ref
            || counter.next_fence == 0
            || counter.next_fence > MAX_FENCE
        {
            return Err(config_error());
        }
        counter.next_fence = counter.next_fence.max(seed);
        Ok(counter)
    }
    pub(crate) fn occupancy(&self, mapping: &ProjectMapping) -> Result<bool> {
        if crate::ownership::migration_hold::read(&self.authority, &mapping.resource_ref, AUTH)
            .map_err(unavailable)?
            .is_some()
        {
            return Ok(true);
        }
        if let Some(binding) =
            claim::read_execution_binding(&self.authority, &mapping.resource_ref, AUTH)
                .map_err(unavailable)?
            && binding.resolved_receipt.is_none()
            && !self.stale_binding_recoverable(mapping)?
        {
            return Ok(true);
        }
        self.execution_lock_held(mapping)
    }

    pub(crate) fn execution_lock_held(&self, mapping: &ProjectMapping) -> Result<bool> {
        let path = self.resource_dir(mapping)?.join("execution.lock");
        let Some(file) = existing_private_lock(&path).map_err(unavailable)? else {
            return Ok(false);
        };
        match file.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(std::fs::TryLockError::WouldBlock) => Ok(true),
            Err(std::fs::TryLockError::Error(e)) => Err(unavailable(e)),
        }
    }

    pub(crate) fn stale_binding_recoverable(&self, mapping: &ProjectMapping) -> Result<bool> {
        let Some(current) = claim::read_current(&self.authority, &mapping.resource_ref, AUTH)
            .map_err(unavailable)?
        else {
            return Ok(false);
        };
        if claim::ensure_live_at(&current, claim::now_seconds().map_err(unavailable)?).is_ok() {
            return Ok(false);
        }
        Ok(!self.execution_lock_held(mapping)?)
    }

    pub(crate) fn quarantine_stale_binding(&self, mapping: &ProjectMapping) -> Result<bool> {
        let Some(current) = claim::read_current(&self.authority, &mapping.resource_ref, AUTH)
            .map_err(unavailable)?
        else {
            return Ok(false);
        };
        if claim::ensure_live_at(&current, claim::now_seconds().map_err(unavailable)?).is_ok() {
            return Ok(false);
        }
        claim::quarantine_expired_execution_binding(
            &self.authority,
            &mapping.resource_ref,
            AUTH,
            &current.claim_id,
            "expired-owner-generation-with-free-target-lock",
        )
        .map_err(claim_error)
    }
}
