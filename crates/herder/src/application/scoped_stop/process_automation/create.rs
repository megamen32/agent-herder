use super::*;

impl ProcessAutomationApplication {
    pub(super) async fn create(
        &self,
        identity: &ConnectionIdentity,
        session_ref: String,
        execution: catalog::ProcessExecution,
        bindings: Vec<catalog::ProcessLeaseBinding>,
        wake_message: String,
        request_key: String,
    ) -> Result<Value, &'static str> {
        if !self.automatic_continuation {
            return Err("automatic_continuation_unsupported");
        }
        let principal = self.principal(identity)?.to_owned();
        if request_key.is_empty()
            || request_key.len() > 4096
            || request_key.chars().any(char::is_control)
            || wake_message.trim().is_empty()
            || wake_message.len() > 16384
        {
            return Err("invalid_request");
        }
        process_bindings::validate_bindings(&bindings).map_err(|_| "invalid_bindings")?;
        self.config
            .grants_for(identity, &bindings)
            .map_err(|_| "resource_grant_required")?;
        let grants = self.grants(identity, &SessionRef(session_ref.clone()))?;
        let (address, _) = self
            .authority
            .resolve_session(
                identity,
                &grants,
                &SessionRef(session_ref.clone()),
                &self.instance,
            )
            .map_err(|_| "session_stopped_or_unavailable")?;
        let migration = self
            .authority
            .migration_decision(
                &self.instance,
                Some(&address.native_session_id),
                Some(&request_key),
            )
            .map_err(|_| "legacy_migration_unavailable")?;
        if migration.blocked {
            return Err("legacy_migration_quarantined");
        }
        let execution_ref = process::execution_ref_for(&principal, &session_ref, &request_key);
        let rule_ref = format!("process-rule:{}", execution_ref.trim_start_matches("exec-"));
        let mut rule = ProcessRule {
            version: 1,
            rule_ref,
            principal,
            session_ref,
            request_key,
            execution_ref,
            execution,
            bindings,
            wake_message,
            admitted_cwd: None,
        };
        // Prepare writes no native effect; the durable rule then authorizes launch.
        rule.admitted_cwd = self.prepare(&rule)?;
        let admission = {
            let (_gate, mut writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
            let held:bool=writer.connection().query_row(
                "SELECT EXISTS(SELECT 1 FROM humanstop_scopes s JOIN humanstop_holds h ON h.scope_ref=s.scope_ref WHERE s.session_ref=?1 AND h.released_at IS NULL) OR EXISTS(SELECT 1 FROM holds WHERE released_at IS NULL AND (session_ref=?1 OR session_ref IN (SELECT scope_ref FROM humanstop_scopes WHERE session_ref=?1)))",
                [&rule.session_ref],|r|r.get(0)).map_err(|_|"store_unavailable")?;
            if held {
                return Err("session_stopped_or_unavailable");
            }
            if self
                .authority
                .migration_for_address(writer.connection(), &address, &rule.request_key)
                .map_err(|_| "legacy_migration_unavailable")?
                .blocked
            {
                return Err("legacy_migration_quarantined");
            }
            // Preserve the serialized identity of a legacy admission on replay.
            if let Some(raw) = writer
                .get_setting(
                    &Self::scope(&rule.principal),
                    &Self::rule_key(&rule.rule_ref),
                )
                .map_err(|_| "store_unavailable")?
            {
                let previous: ProcessRule =
                    serde_json::from_str(&raw).map_err(|_| "store_unavailable")?;
                if previous.admitted_cwd.is_none() {
                    rule.admitted_cwd = None;
                }
            }
            writer
                .put_setting_once(
                    &Self::scope(&rule.principal),
                    &Self::rule_key(&rule.rule_ref),
                    &serde_json::to_string(&rule).map_err(|_| "invalid_request")?,
                    &crate::application::scoped_stop::mcp_deliver::utc_now()
                        .map_err(|_| "clock_unavailable")?,
                )
                .map_err(|_| "store_unavailable")?
        };
        if admission == SettingAdmission::Conflict {
            return Err("idempotency_conflict");
        }
        if let Err(code) = self.ensure_state(&rule) {
            return Ok(registered_pending(&rule, code));
        }
        match self
            .reconcile_rule(identity, &rule, admission == SettingAdmission::Stored)
            .await
        {
            Ok(value) => Ok(value),
            Err(code) => Ok(registered_pending(&rule, code)),
        }
    }
    pub(super) fn change_wait(
        &self,
        identity: &ConnectionIdentity,
        rule_ref: &str,
        revision: u64,
        phase: &str,
        message: Option<String>,
    ) -> Result<Value, &'static str> {
        let (rule, _) = self.authorized_rule(identity, rule_ref)?;
        if message
            .as_ref()
            .is_some_and(|m| m.trim().is_empty() || m.len() > 16384)
        {
            return Err("invalid_request");
        }
        let dir = self
            .store
            .execution_directory(&rule.execution_ref)
            .map_err(|_| "execution_unavailable")?;
        let Some(_gate) = wake_lock(&dir.join("wake.lock")).map_err(|_| "wake_gate_unavailable")?
        else {
            return Err("wake_dispatch_in_progress");
        };
        let (actual, mut state) = self.read_state(&rule)?;
        if actual != revision {
            return Err("revision_conflict");
        }
        if phase == "armed" {
            if !matches!(state.phase.as_str(), "paused" | "armed" | "prepared")
                || self.intent_state(&rule)?.is_some()
            {
                return Err("wait_already_resolved");
            }
            state.wake_cancelled = false;
            state.wake_message = message;
        } else {
            state.wake_cancelled = true;
            state.cancel_generation = state.cancel_generation.saturating_add(1);
        }
        state.phase = phase.into();
        if !self.state_cas(&rule, revision, &state)? {
            return Err("revision_conflict");
        }
        self.snapshot_value(&rule)
    }
    pub(super) fn bind(
        &self,
        identity: &ConnectionIdentity,
        execution_ref: &str,
        binding: catalog::ProcessLeaseBinding,
    ) -> Result<Value, &'static str> {
        let principal = self.principal(identity)?;
        self.config
            .grants_for(identity, std::slice::from_ref(&binding))
            .map_err(|_| "resource_grant_required")?;
        let snapshot = self
            .store
            .status(execution_ref)
            .map_err(|_| "execution_unavailable")?;
        if snapshot.record.principal_ref != principal {
            return Err("unauthorized");
        }
        let grants = self.grants(identity, &SessionRef(snapshot.record.session_ref.clone()))?;
        self.authority
            .resolve_session(
                identity,
                &grants,
                &SessionRef(snapshot.record.session_ref.clone()),
                &self.instance,
            )
            .map_err(|_| "session_stopped_or_unavailable")?;
        if !snapshot.confirmed_live {
            return Err("execution_not_confirmed_live");
        }
        let dir = self
            .store
            .execution_directory(execution_ref)
            .map_err(|_| "execution_unavailable")?;
        let Some(_gate) = wake_lock(&dir.join("wake.lock")).map_err(|_| "wake_gate_unavailable")?
        else {
            return Err("execution_busy");
        };
        let (_scope, _writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
        process_bindings::add_delegation(&self.store, execution_ref, principal, binding)
            .map_err(|_| "binding_failed")?;
        Ok(json!({"execution_ref":execution_ref,"status":"bound"}))
    }
}
