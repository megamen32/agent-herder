use super::*;

impl ProcessAutomationApplication {
    /// Resume only an explicit persisted registration. Read/discovery cannot launch work.
    /// Serialize process launch admission with HumanStop. The worker owns an
    /// already admitted execution after this bounded supervisor call returns.
    pub(super) fn admit_prepared_launch(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        rule: &ProcessRule,
        expected_revision: u64,
        expected_cancel_generation: u64,
    ) -> Result<bool, &'static str> {
        if !self.automatic_continuation {
            return Ok(false);
        }
        let (address, generation) = self
            .authority
            .resolve_session(
                identity,
                grants,
                &SessionRef(rule.session_ref.clone()),
                &self.instance,
            )
            .map_err(|_| "session_stopped_or_unavailable")?;
        let (_gate, writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
        let (revision, raw) = writer
            .get_setting_versioned(
                &Self::scope(&rule.principal),
                &Self::state_key(&rule.rule_ref),
            )
            .map_err(|_| "store_unavailable")?
            .ok_or("wait_state_missing")?;
        let state: WaitState = serde_json::from_str(&raw).map_err(|_| "store_unavailable")?;
        if revision != expected_revision
            || state.cancel_generation != expected_cancel_generation
            || state.settled()
        {
            return Ok(false);
        }
        let key = Self::task_key(rule);
        let binding = crate::application::scoped_stop::ReceiptBinding {
            intent_id: "process-launch",
            principal: &rule.principal,
            target_ref: &rule.session_ref,
            request_key: &key,
            address: &address,
        };
        if !crate::application::scoped_stop::scope_allowed(
            writer.connection(),
            &binding,
            &generation,
            &self.authority.generation,
        )
        .map_err(|_| "session_stopped_or_unavailable")?
        {
            return Ok(false);
        }
        let migration = self
            .authority
            .migration_for_address(writer.connection(), &address, &rule.request_key)
            .map_err(|_| "legacy_migration_unavailable")?;
        if migration.blocked {
            return Ok(false);
        }
        // Keep the exact canonical gate through the supervisor's launch
        // admission, so a stop that wins this gate prevents a new command.
        self.store
            .launch_prepared(&rule.execution_ref, &self.config.worker)
            .map_err(|_| "execution_launch_unavailable")?;
        Ok(true)
    }
}
