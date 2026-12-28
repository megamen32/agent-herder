use super::*;

impl WaitAutomationApplication {
    pub(super) fn change(
        &self,
        identity: &ConnectionIdentity,
        reference: &str,
        revision: u64,
        phase: &str,
    ) -> Result<Value> {
        let (rule, _) = self.authorized_rule(identity, reference, true)?;
        let Some(_wake) = wake_lock(&self.authority, reference)? else {
            return Err("wake_dispatch_in_progress");
        };
        self.ensure_state(&rule)?;
        let (actual, mut state) = self.read_state(&rule)?;
        if !state.change_phase(actual, revision, phase)? {
            return self.snapshot(&rule);
        }
        if !self.state_cas(&rule, revision, &state)? {
            return Err("revision_conflict");
        }
        self.snapshot(&rule)
    }
    pub(super) fn update(
        &self,
        identity: &ConnectionIdentity,
        reference: &str,
        revision: u64,
        rule: catalog::AutomationRule,
    ) -> Result<Value> {
        if !self.automatic_continuation.load(Ordering::Relaxed) {
            return Err(CONTINUATION_UNSUPPORTED);
        }
        let (saved, _) = self.authorized_rule(identity, reference, true)?;
        Self::validate_request(&rule, &saved.request_key)?;
        let message = match (&saved.rule, &rule) {
            (
                catalog::AutomationRule::Timer { trigger: a, .. },
                catalog::AutomationRule::Timer {
                    trigger: b,
                    wake_message,
                    ..
                },
            ) if a == b => wake_message,
            (
                catalog::AutomationRule::SessionCompletion {
                    dependencies: a, ..
                },
                catalog::AutomationRule::SessionCompletion {
                    dependencies: b,
                    wake_message,
                    ..
                },
            ) if a == b => wake_message,
            _ => return Err("wait_trigger_immutable"),
        };
        let Some(_wake) = wake_lock(&self.authority, reference)? else {
            return Err("wake_dispatch_in_progress");
        };
        let (actual, mut state) = self.read_state(&saved)?;
        if actual != revision {
            return Err("revision_conflict");
        }
        if !matches!(state.phase.as_str(), "armed" | "paused")
            || self.intent_state(&saved)?.is_some()
        {
            return Err("wait_already_resolved");
        }
        let sources = self.proof_sources(identity, &saved)?;
        let mut locked = wait_sources::lock_sources(if saved.dependencies.is_empty() {
            sources.clone()
        } else {
            self.registry.all_sources()?
        })?;
        for (source, proof) in sources.iter().zip(saved.all_proofs()) {
            source.validate_locked(proof, &wait_sources::locked_for(&mut locked, proof)?.writer)?;
        }
        if let catalog::AutomationRule::SessionCompletion { dependencies, .. } = &saved.rule {
            reject_cycle(&locked, &saved.principal, &saved.session_ref, dependencies)?;
        }
        state.phase = "armed".into();
        state.wake_cancelled = false;
        state.wake_message = Some(message.clone());
        if !Self::state_cas_locked(
            &mut wait_sources::locked_for(&mut locked, &saved.target)?.writer,
            &saved,
            revision,
            &state,
        )? {
            return Err("revision_conflict");
        }
        drop(locked);
        self.snapshot(&saved)
    }
    pub(crate) fn human_stop_active(
        &self,
        identity: &ConnectionIdentity,
        target: &SessionAddress,
    ) -> bool {
        self.wait_status_current(
            identity,
            &target.native_session_id,
            Some(&target.instance.node.0),
        )
        .ok()
        .is_some_and(|proof| proof["reason"] == "human_stop_active")
    }

    pub(in super::super) fn recovery_binding(
        &self,
        identity: &ConnectionIdentity,
        target: &SessionAddress,
    ) -> std::result::Result<Option<SessionRef>, GateError> {
        if target.instance != self.source.instance {
            return Err(GateError::Invalid);
        }
        let proof = self
            .wait_status_current(
                identity,
                &target.native_session_id,
                Some(&target.instance.node.0),
            )
            .map_err(|_| GateError::Unavailable)?;
        if proof["complete"] != true || proof["blocked"] != false {
            return Err(GateError::Unavailable);
        }
        match (
            proof["mapped"].as_bool(),
            proof["sessionRefs"].as_array().map(Vec::as_slice),
        ) {
            (Some(false), Some([])) if proof["reason"] == "native_session_not_registered" => {
                Ok(None)
            }
            (Some(true), Some([session])) => session
                .as_str()
                .map(|id| Some(SessionRef(id.to_owned())))
                .ok_or(GateError::Unavailable),
            _ => Err(GateError::Unavailable),
        }
    }
}
