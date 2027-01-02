use super::*;

impl ProcessAutomationApplication {
    pub(super) fn prepare(&self, rule: &ProcessRule) -> Result<Option<CwdBinding>, &'static str> {
        match &rule.execution {
            catalog::ProcessExecution::Start {
                argv,
                cwd,
                deadline_unix_ms,
                stop_grace_ms,
                scratch,
            } => {
                if let Some(request) = scratch {
                    let policy = self
                        .config
                        .scratch_policy
                        .as_ref()
                        .ok_or("scratch_policy_not_configured")?;
                    if request.policy_ref != policy.policy_ref {
                        return Err("scratch_policy_mismatch");
                    }
                }
                self.store
                    .prepare_start(StartRequest {
                        io: None,
                        principal_ref: rule.principal.clone(),
                        session_ref: rule.session_ref.clone(),
                        request_key: rule.request_key.clone(),
                        argv: argv.clone(),
                        cwd: cwd.into(),
                        deadline_unix_ms: *deadline_unix_ms,
                        stop_grace_ms: stop_grace_ms.unwrap_or(2000),
                        scratch: scratch.clone(),
                    })
                    .map_err(|_| "execution_prepare_failed")?;
            }
            catalog::ProcessExecution::Attach {
                pid,
                boot_id,
                start_ticks,
                deadline_unix_ms,
            } => {
                // Replaying an admitted attach uses the persisted immutable identity.
                let process = match self.store.status(&rule.execution_ref) {
                    Ok(s) => match s.record.request {
                        process::ExecutionRequest::Attach(r) => r.process,
                        _ => return Err("idempotency_conflict"),
                    },
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        let p = process::capture_process(*pid, &self.config.node_ref)
                            .map_err(|_| "process_identity_unavailable")?;
                        if boot_id.as_ref().is_some_and(|v| v != &p.boot_id)
                            || start_ticks.is_some_and(|v| v != p.start_ticks)
                        {
                            return Err("process_identity_mismatch");
                        }
                        p
                    }
                    Err(_) => return Err("execution_unavailable"),
                };
                if process.pid != *pid
                    || boot_id.as_ref().is_some_and(|v| v != &process.boot_id)
                    || start_ticks.is_some_and(|v| v != process.start_ticks)
                {
                    return Err("idempotency_conflict");
                }
                self.store
                    .prepare_attach(AttachRequest {
                        principal_ref: rule.principal.clone(),
                        session_ref: rule.session_ref.clone(),
                        request_key: rule.request_key.clone(),
                        process,
                        deadline_unix_ms: *deadline_unix_ms,
                    })
                    .map_err(|_| "execution_prepare_failed")?;
            }
            catalog::ProcessExecution::RemoteStart {
                executor_ref,
                argv,
                cwd,
                deadline_unix_ms,
                stop_grace_ms,
            } => {
                let executor = self
                    .config
                    .remote_executors
                    .iter()
                    .find(|e| e.executor_ref == *executor_ref)
                    .ok_or("remote_executor_not_configured")?
                    .clone();
                if executor.deadline_capability
                    != process::remote::RemoteDeadlineCapability::LinuxBootWatchdogV1
                {
                    return Err("remote_executor_deadline_unavailable");
                }
                self.store
                    .prepare_remote_start(process::remote::RemoteStartRequest {
                        principal_ref: rule.principal.clone(),
                        session_ref: rule.session_ref.clone(),
                        request_key: rule.request_key.clone(),
                        argv: argv.clone(),
                        cwd: cwd.into(),
                        deadline_unix_ms: *deadline_unix_ms,
                        stop_grace_ms: stop_grace_ms.unwrap_or(2000),
                        executor,
                    })
                    .map_err(|_| "remote_execution_prepare_failed")?;
            }
        }
        process_bindings::write_delegation(
            &self.store,
            &rule.execution_ref,
            &rule.principal,
            &self.config.resources,
            rule.bindings.clone(),
        )
        .map_err(|_| "binding_prepare_failed")?;
        let record = self
            .store
            .status(&rule.execution_ref)
            .map_err(|_| "execution_unavailable")?
            .record;
        crate::application::process_evidence::capture_source(&self.store, &record)
            .map_err(|_| "source_evidence_unavailable")?;
        Ok(match record.request {
            process::ExecutionRequest::Start(spec) => Some(CwdBinding {
                version: 1,
                rule_ref: rule.rule_ref.clone(),
                execution_ref: record.execution_ref,
                rule_hash: CwdBinding::rule_hash(
                    &serde_json::to_string(rule).map_err(|_| "invalid_request")?,
                ),
                payload_hash: record.payload_hash,
                cwd: spec.cwd,
            }),
            _ => None,
        })
    }
    pub(super) fn authorized_rule(
        &self,
        identity: &ConnectionIdentity,
        rule_ref: &str,
    ) -> Result<(ProcessRule, Vec<Grant>), &'static str> {
        let principal = self.principal(identity)?;
        let rule = self
            .read_rule(principal, rule_ref)?
            .ok_or("rule_not_found")?;
        let session = SessionRef(rule.session_ref.clone());
        let grants = self.grants(identity, &session)?;
        self.authority
            .resolve_session_read(identity, &grants, &session, &self.instance)
            .map_err(|_| "session_unavailable")?;
        Ok((rule, grants))
    }
    pub(super) fn snapshot_value(&self, rule: &ProcessRule) -> Result<Value, &'static str> {
        let (revision, state) = self.read_state(rule)?;
        let snapshot = self
            .store
            .status(&rule.execution_ref)
            .map_err(|_| "execution_unavailable")?;
        // Diagnostic joins are advisory. Failure to read one fact remains
        // explicit and never authorizes a wake or hides the canonical snapshot.
        let (address, intent, hold_active) = match self.authority.lock() {
            Ok((_gate, writer)) => {
                let address=writer.connection().query_row(
                    "SELECT b.native_session_id FROM session_bindings b JOIN humanstop_sessions s ON s.session_ref=b.session_ref WHERE b.session_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3 AND s.authority_generation=?4",
                    rusqlite::params![rule.session_ref,self.instance.node.0,self.instance.instance_id,self.authority.generation],|r|r.get::<_,String>(0))
                    .optional().ok().flatten().map(|native_session_id|SessionAddress{instance:self.instance.clone(),native_session_id});
                let intent=writer.connection().query_row(
                    "SELECT state FROM intents WHERE task_id=?1 AND principal=?2 AND target=?3 AND request_key=?4",
                    rusqlite::params![Self::task_id(rule),rule.principal,rule.session_ref,Self::task_key(rule)],|r|r.get::<_,String>(0))
                    .optional().map_err(|_|());
                let held=writer.connection().query_row(
                    "SELECT EXISTS(SELECT 1 FROM humanstop_holds WHERE released_at IS NULL AND (scope_ref='global' OR scope_ref=('session:'||?1) OR scope_ref IN (SELECT scope_ref FROM humanstop_scopes WHERE session_ref=?1))) OR EXISTS(SELECT 1 FROM holds WHERE released_at IS NULL AND (session_ref='global' OR session_ref=?1 OR session_ref IN (SELECT scope_ref FROM humanstop_scopes WHERE session_ref=?1)))",
                    [&rule.session_ref],|r|r.get::<_,bool>(0)).ok();
                (address, intent, held)
            }
            Err(_) => (None, Err(()), None),
        };
        let observed_at_unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|d| u64::try_from(d.as_millis()).ok())
            .ok_or("clock_unavailable")?;
        let diagnostics = process_diagnostics::observe(
            &self.store,
            &snapshot,
            &self.config,
            &PrincipalId(rule.principal.clone()),
            &rule.bindings,
            WaitDiagnosticContext {
                phase: &state.phase,
                intent_state: intent.as_ref().map(|v| v.as_deref()).map_err(|_| ()),
                hold_active,
                native_idle_blocked: None,
            },
            observed_at_unix_ms,
        );
        Ok(
            json!({"rule_ref":rule.rule_ref,"kind":"process_completion","session_ref":rule.session_ref,
            "execution_ref":rule.execution_ref,"controller_node":self.config.node_ref,
            "executor_node":snapshot.record.executor_node_ref(),
            "revision":revision,"wait":state,"execution":snapshot,
            "bindings":rule.bindings,"delivery_status":intent.as_ref().ok().and_then(|v|v.as_deref()),
            "wait_target":{"session_ref":rule.session_ref,"complete":address.is_some(),"address":address},
            "diagnostics":diagnostics,
            "source_evidence":self.store.execution_directory(&rule.execution_ref).ok().map(|d|d.join("source.json")),
            "completion_evidence":self.store.execution_directory(&rule.execution_ref).ok().map(|d|d.join("completion-evidence.json")).filter(|p|p.exists()),
            "instruction":if state.phase=="armed"{"End the current turn; Herder owns the wait and will deliver the receipt."}else{"Inspect the durable wait and execution receipt."}}),
        )
    }
    pub(super) fn task_key(rule: &ProcessRule) -> String {
        format!("process-wake:{}", rule.rule_ref)
    }
    pub(super) fn task_id(rule: &ProcessRule) -> String {
        let raw = serde_json::to_vec(&(
            "mcp-deliver-v1",
            &rule.principal,
            &rule.session_ref,
            &Self::task_key(rule),
        ))
        .unwrap_or_default();
        format!("mcp-delivery-task:{}", hex(&Sha256::digest(raw)))
    }
    pub(super) fn intent_state(&self, rule: &ProcessRule) -> Result<Option<String>, &'static str> {
        let (_gate, writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
        writer.connection().query_row("SELECT state FROM intents WHERE task_id=?1 AND principal=?2 AND target=?3 AND request_key=?4",
            rusqlite::params![Self::task_id(rule),rule.principal,rule.session_ref,Self::task_key(rule)],|r|r.get(0))
            .optional().map_err(|_|"store_unavailable")
    }
}
