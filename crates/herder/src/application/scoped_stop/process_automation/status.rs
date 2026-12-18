use super::*;

impl ProcessAutomationApplication {
    /// Used by multi-owner routing; this reads only the exact authority, never an adapter.
    pub fn owns_rule(&self, principal: &str, rule_ref: &str) -> Result<bool, ()> {
        self.read_rule(principal, rule_ref)
            .map(|r| r.is_some())
            .map_err(|_| ())
    }
    pub fn execution_session(
        &self,
        principal: &str,
        execution_ref: &str,
    ) -> Result<Option<String>, ()> {
        match self.store.status(execution_ref) {
            Ok(s) if s.record.principal_ref == principal => Ok(Some(s.record.session_ref)),
            Ok(_) => Ok(None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(()),
        }
    }
    /// Query only canonical metadata. Never contact a harness or reconcile a job.
    pub(super) fn wait_status(
        &self,
        identity: &ConnectionIdentity,
        native: &str,
        node: Option<&str>,
    ) -> Result<Value, &'static str> {
        self.principal(identity)?;
        if node.is_some_and(|n| n != self.instance.node.0) {
            return Err("owner_node_mismatch");
        }
        let decision = self
            .authority
            .migration_decision(&self.instance, Some(native), None)
            .map_err(|_| "legacy_migration_unavailable")?;
        let mut value = if decision.blocked {
            json!({"version":1,"configured":true,"complete":true,"blocked":true,
                "reason":decision.reason,"mapped":false,"sessionRefs":[],"ruleRefs":[],
                "migrationRecordRefs":decision.record_refs,"observedAt":crate::application::scoped_stop::mcp_deliver::utc_now().map_err(|_|"clock_unavailable")?})
        } else {
            self.wait_status_unquarantined(identity, native, node)?
        };
        value["migration"] = decision.proof;
        Ok(value)
    }
    pub(super) fn wait_status_unquarantined(
        &self,
        identity: &ConnectionIdentity,
        native: &str,
        node: Option<&str>,
    ) -> Result<Value, &'static str> {
        let principal = self.principal(identity)?;
        if native.is_empty() || native.len() > 4096 || native.chars().any(char::is_control) {
            return Err("invalid_native_session");
        }
        let observed = crate::application::scoped_stop::mcp_deliver::utc_now()
            .map_err(|_| "clock_unavailable")?;
        let response = |blocked: bool, reason: &str, sessions: Vec<String>, rules: Vec<String>| {
            json!({
            "version":1,"configured":true,"complete":true,"blocked":blocked,"reason":reason,
            "mapped":!sessions.is_empty(),"sessionRefs":sessions,"ruleRefs":rules,"observedAt":observed})
        };
        if node.is_some_and(|n| n != self.instance.node.0) {
            return Ok(response(true, "owner_node_mismatch", vec![], vec![]));
        }
        let session = {
            let (_gate, writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
            let global_held:bool=writer.connection().query_row(
                "SELECT EXISTS(SELECT 1 FROM humanstop_holds WHERE scope_ref='global' AND released_at IS NULL) OR EXISTS(SELECT 1 FROM holds WHERE session_ref='global' AND released_at IS NULL)",
                [],|r|r.get(0)).map_err(|_|"store_unavailable")?;
            if global_held {
                return Ok(response(true, "human_stop_active", vec![], vec![]));
            }
            let mut stmt=writer.connection().prepare("SELECT session_ref FROM session_bindings WHERE node_ref=?1 AND instance_id=?2 AND native_session_id=?3").map_err(|_|"store_unavailable")?;
            let rows = stmt
                .query_map(
                    rusqlite::params![self.instance.node.0, self.instance.instance_id, native],
                    |r| r.get::<_, String>(0),
                )
                .map_err(|_| "store_unavailable")?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| "store_unavailable")?;
            match rows.as_slice() {
                [] => {
                    return Ok(response(
                        false,
                        "native_session_not_registered",
                        vec![],
                        vec![],
                    ));
                }
                [session] => session.clone(),
                _ => return Ok(response(true, "ambiguous_native_session", rows, vec![])),
            }
        };
        let grants = self.grants(identity, &SessionRef(session.clone()))?;
        let (_, scope_generation) = self
            .authority
            .resolve_session_read(
                identity,
                &grants,
                &SessionRef(session.clone()),
                &self.instance,
            )
            .map_err(|_| "session_unavailable")?;
        // Hold the registration gate through the snapshot, including rules
        // whose durable admission precedes their initial armed state.
        let (_gate, writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
        let still_bound:bool=writer.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM session_bindings b JOIN humanstop_sessions s ON s.session_ref=b.session_ref WHERE b.session_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3 AND b.native_session_id=?4 AND s.authority_generation=?5 AND s.scope_generation=?6)",
            rusqlite::params![session,self.instance.node.0,self.instance.instance_id,native,self.authority.generation,scope_generation],|r|r.get(0)).map_err(|_|"store_unavailable")?;
        if !still_bound {
            return Err("session_binding_changed");
        }
        let held:bool=writer.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM humanstop_holds WHERE released_at IS NULL AND (scope_ref='global' OR scope_ref=('session:'||?1) OR scope_ref IN (SELECT scope_ref FROM humanstop_scopes WHERE session_ref=?1))) OR EXISTS(SELECT 1 FROM holds WHERE released_at IS NULL AND (session_ref='global' OR session_ref=?1 OR session_ref IN (SELECT scope_ref FROM humanstop_scopes WHERE session_ref=?1)))",
            [&session],|r|r.get(0)).map_err(|_|"store_unavailable")?;
        if held {
            return Ok(response(true, "human_stop_active", vec![session], vec![]));
        }
        let scope = Self::scope(principal);
        let rows = {
            let mut stmt=writer.connection().prepare("SELECT setting_key,value_json FROM settings WHERE scope=?1 AND setting_key LIKE 'rule:%'").map_err(|_|"store_unavailable")?;

            stmt.query_map([&scope], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|_| "store_unavailable")?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "store_unavailable")?
        };
        let mut blocked = Vec::new();
        for (key, raw) in rows {
            let rule: ProcessRule = serde_json::from_str(&raw).map_err(|_| "store_unavailable")?;
            if rule.version != 1
                || rule.principal != principal
                || key != Self::rule_key(&rule.rule_ref)
            {
                return Err("invalid_process_rule");
            }
            if rule.session_ref != session {
                continue;
            }
            let Some(raw) = writer
                .get_setting(&scope, &Self::state_key(&rule.rule_ref))
                .map_err(|_| "store_unavailable")?
            else {
                blocked.push(rule.rule_ref);
                continue;
            };
            let state: WaitState = serde_json::from_str(&raw).map_err(|_| "store_unavailable")?;
            if !matches!(
                state.phase.as_str(),
                "prepared"
                    | "armed"
                    | "dispatching"
                    | "waiting_receipt"
                    | "delivery_unknown"
                    | "ready"
                    | "confirmed"
                    | "cancelled"
                    | "paused"
                    | "rejected"
            ) {
                return Err("invalid_wait_state");
            }
            let complete = self
                .store
                .status(&rule.execution_ref)
                .ok()
                .is_some_and(|snapshot| {
                    let record = &snapshot.record;
                    if record.principal_ref != principal
                        || record.session_ref != session
                        || record.execution_ref != rule.execution_ref
                        || record.request_key != rule.request_key
                        || record.node_ref != self.config.node_ref
                        || record.finalization_pending
                    {
                        return false;
                    }
                    let Some(receipt) = &record.receipt else {
                        return false;
                    };
                    if receipt.execution_ref != rule.execution_ref
                        || receipt.node_ref != record.executor_node_ref()
                        || !receipt.tree_complete
                        || receipt.process_may_be_running
                    {
                        return false;
                    }
                    match (&record.request, &rule.execution) {
                        (
                            process::ExecutionRequest::RemoteStart(spec),
                            catalog::ProcessExecution::RemoteStart {
                                executor_ref,
                                argv,
                                cwd,
                                deadline_unix_ms,
                                stop_grace_ms,
                            },
                        ) => {
                            // The controller record cannot substitute a local PID or
                            // an old executor configuration for exact terminal proof.
                            record.process.is_none()
                                && record.observed_members.is_empty()
                                && record.tree_scope.is_none()
                                && spec.principal_ref == principal
                                && spec.session_ref == session
                                && spec.request_key == rule.request_key
                                && spec.executor.executor_ref == *executor_ref
                                && spec.argv == *argv
                                && spec.cwd.as_path() == Path::new(cwd)
                                && spec.deadline_unix_ms == *deadline_unix_ms
                                && spec.stop_grace_ms == stop_grace_ms.unwrap_or(2000)
                                && self
                                    .config
                                    .remote_executors
                                    .iter()
                                    .find(|e| e.executor_ref == *executor_ref)
                                    == Some(&spec.executor)
                                && self
                                    .store
                                    .execution_directory(&rule.execution_ref)
                                    .ok()
                                    .is_some_and(|dir| {
                                        matches!(
                                            process::remote_terminal_observed_at(record, &dir),
                                            Ok(Some(_))
                                        )
                                    })
                        }
                        (process::ExecutionRequest::RemoteStart(_), _)
                        | (_, catalog::ProcessExecution::RemoteStart { .. }) => false,
                        _ => true,
                    }
                });
            let delivery_clear = if complete {
                // Cancelling a wake cannot erase an uncertain handoff. Read
                // the exact original intent while the canonical gate is held.
                let task = Self::task_id(&rule);
                let wake_key = Self::task_key(&rule);
                let mut statement=writer.connection().prepare(
                    "SELECT task_id,principal,target,request_key,state FROM intents WHERE task_id=?1 OR (principal=?2 AND target=?3 AND request_key=?4) LIMIT 2")
                    .map_err(|_|"store_unavailable")?;
                let rows = statement
                    .query_map(
                        rusqlite::params![task, rule.principal, rule.session_ref, wake_key],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, String>(3)?,
                                r.get::<_, String>(4)?,
                            ))
                        },
                    )
                    .map_err(|_| "store_unavailable")?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| "store_unavailable")?;
                let intent = match rows.as_slice() {
                    [] => Ok(None),
                    [(actual_task, principal, target, key, intent)]
                        if actual_task == &task
                            && principal == &rule.principal
                            && target == &rule.session_ref
                            && key == &wake_key =>
                    {
                        Ok(Some(intent.as_str()))
                    }
                    _ => Err(()),
                };
                if state
                    .delivery_task
                    .as_ref()
                    .is_some_and(|pointer| pointer != &task)
                {
                    false
                } else {
                    match (state.phase.as_str(), intent) {
                        ("ready", Ok(None)) => true,
                        ("confirmed", Ok(Some("confirmed"))) => true,
                        ("cancelled", Ok(None | Some("confirmed" | "rejected"))) => {
                            state.wake_cancelled
                        }
                        _ => false,
                    }
                }
            } else {
                false
            };
            if !delivery_clear {
                blocked.push(rule.rule_ref)
            }
        }
        blocked.sort();
        Ok(response(
            !blocked.is_empty(),
            if blocked.is_empty() {
                "no_process_wait"
            } else {
                "process_wait_active"
            },
            vec![session],
            blocked,
        ))
    }
}
