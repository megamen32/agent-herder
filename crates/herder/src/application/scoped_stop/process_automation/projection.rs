//! A bounded graph projection through the process application's existing
//! stronger principal, session read AND session write grants. The general
//! callback reader cannot call this from an inferred principal or bypass it.
use super::*;
#[path = "projection_kind.rs"]
mod kind;
use kind::Proof;
const MAX_RULES: usize = 200;

impl ProcessAutomationApplication {
    /// Read the actual armed process registrations using the verified caller.
    /// No adapter, launch, reconciliation, write gate or retention cleanup.
    /// Targets are execution refs, not synthetic session refs.
    pub fn armed_process_waits(
        &self,
        identity: &ConnectionIdentity,
    ) -> Result<Value, &'static str> {
        let principal = self.principal(identity)?;
        let reader = self
            .authority
            .read_snapshot()
            .map_err(|_| "scope_unavailable")?;
        let db = reader.connection();
        db.execute_batch("BEGIN").map_err(|_| "store_unavailable")?;
        let mut statement = db.prepare(
            "SELECT r.setting_key,r.value_json,s.value_json,b.value_json FROM settings r
             LEFT JOIN settings s ON s.scope=r.scope AND s.setting_key='state:'||substr(r.setting_key,6)
             LEFT JOIN settings b ON b.scope=r.scope AND b.setting_key='cwd-binding:'||substr(r.setting_key,6)
             WHERE r.scope=?1 AND substr(r.setting_key,1,5)='rule:'
             ORDER BY r.updated_at DESC,r.setting_key LIMIT ?2",
        ).map_err(|_| "store_unavailable")?;
        let mut rows = statement
            .query(rusqlite::params![
                Self::scope(principal),
                (MAX_RULES + 1) as u32
            ])
            .map_err(|_| "store_unavailable")?;
        let mut complete = true;
        let mut external_waits = Vec::new();
        let now = process::unix_millis().map_err(|_| "clock_unavailable")?;
        let mut seen = 0;
        while let Some(row) = rows.next().map_err(|_| "store_unavailable")? {
            if seen == MAX_RULES {
                complete = false;
                break;
            }
            seen += 1;
            let (Ok(key), Ok(raw), Ok(Some(state_raw)), Ok(binding_raw)) = (
                row.get::<_, String>(0),
                row.get::<_, String>(1),
                row.get::<_, Option<String>>(2),
                row.get::<_, Option<String>>(3),
            ) else {
                complete = false;
                continue;
            };
            let (Ok(rule), Ok(state)) = (
                serde_json::from_str::<ProcessRule>(&raw),
                serde_json::from_str::<WaitState>(&state_raw),
            ) else {
                complete = false;
                continue;
            };
            let expected =
                process::execution_ref_for(principal, &rule.session_ref, &rule.request_key);
            if rule.version != 1
                || rule.principal != principal
                || key != Self::rule_key(&rule.rule_ref)
                || rule.execution_ref != expected
                || rule.rule_ref != format!("process-rule:{}", expected.trim_start_matches("exec-"))
            {
                complete = false;
                continue;
            }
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
                complete = false;
                continue;
            }
            if state.phase != "armed" || state.wake_cancelled {
                continue;
            }
            // This is the same current grant policy as authorized_rule, and
            // unlike the callback facade it requires both read and write.
            let session = SessionRef(rule.session_ref.clone());
            let Ok(grants) = self.grants_with_snapshot(identity, &session, Some(db)) else {
                complete = false;
                continue;
            };
            // Same canonical SessionRegistry resolution and active authority
            // generation as resolve_session_read, but on this already checked
            // snapshot, so no nested reader-pool lease can block the graph.
            if identity
                .authorize(
                    &grants,
                    &PrivateResource::Session(session.clone()),
                    Action::Read,
                )
                .is_err()
            {
                complete = false;
                continue;
            }
            use crate::application::target::SessionRegistry;
            let Ok(Some(address)) = reader.resolve(&session) else {
                complete = false;
                continue;
            };
            let bound: bool = address.instance == self.instance && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM humanstop_sessions WHERE session_ref=?1 AND authority_generation=?2)",
                rusqlite::params![rule.session_ref,self.authority.generation],
                |r| r.get(0),
            ).map_err(|_| "store_unavailable")?;
            if !bound
                || self
                    .authority
                    .migration_for_address(db, &address, &rule.request_key)
                    .map_err(|_| "legacy_migration_unavailable")?
                    .blocked
            {
                complete = false;
                continue;
            }
            let held: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM humanstop_holds WHERE released_at IS NULL AND (scope_ref='global' OR scope_ref=('session:'||?1) OR scope_ref IN (SELECT scope_ref FROM humanstop_scopes WHERE session_ref=?1)))
                 OR EXISTS(SELECT 1 FROM holds WHERE released_at IS NULL AND (session_ref='global' OR session_ref=?1 OR session_ref IN (SELECT scope_ref FROM humanstop_scopes WHERE session_ref=?1)))",
                [&rule.session_ref], |r|r.get(0),
            ).map_err(|_| "store_unavailable")?;
            if held {
                complete = false;
                continue;
            }
            if state
                .delivery_task
                .as_ref()
                .is_some_and(|task| task != &Self::task_id(&rule))
            {
                complete = false;
                continue;
            }
            let Ok(snapshot) = self.store.status_read_only(&rule.execution_ref) else {
                complete = false;
                continue;
            };
            let record = &snapshot.record;
            let binding = match binding_raw {
                None => None,
                Some(raw_binding) => {
                    let Ok(binding) = serde_json::from_str::<CwdBinding>(&raw_binding) else {
                        complete = false;
                        continue;
                    };
                    if !binding.matches(&rule, &raw, record) {
                        complete = false;
                        continue;
                    }
                    Some(binding)
                }
            };
            if record.principal_ref != principal
                || record.session_ref != rule.session_ref
                || record.execution_ref != rule.execution_ref
                || record.request_key != rule.request_key
                || record.node_ref != self.config.node_ref
                || !matches_request(&rule, record, &self.config, binding.as_ref())
            {
                complete = false;
                continue;
            }
            let proof = match snapshot.observation {
                ExecutionObservation::Pending => Proof::Pending,
                ExecutionObservation::ConfirmedLive => Proof::Live,
                ExecutionObservation::Terminal => Proof::Terminal,
                ExecutionObservation::Unknown => Proof::Unknown,
            };
            let terminal_proven = record.receipt.as_ref().is_some_and(|r| {
                r.execution_ref == rule.execution_ref
                    && r.node_ref == record.executor_node_ref()
                    && r.tree_complete
                    && !r.process_may_be_running
                    && !record.finalization_pending
                    && (!matches!(&record.request, process::ExecutionRequest::RemoteStart(_))
                        || self
                            .store
                            .execution_directory(&rule.execution_ref)
                            .ok()
                            .is_some_and(|dir| {
                                matches!(
                                    process::remote_terminal_observed_at(record, &dir),
                                    Ok(Some(_))
                                )
                            }))
            });
            let deadline = record.request.deadline();
            let (status, proven, expired) = kind::status(proof, terminal_proven, deadline, now);
            complete &= proven;
            let mut projected = json!({"waiter":rule.session_ref,"kind":"process","target_ref":rule.execution_ref,"status":status});
            if let Some(deadline) = deadline {
                projected["deadline_unix_ms"] = json!(deadline);
                projected["expired"] = json!(expired);
            }
            external_waits.push(projected);
        }
        Ok(
            json!({"scope":"authorized_process_waits","complete":complete,"external_waits":external_waits}),
        )
    }
}

// Bind the exact immutable execution request to the admitted process rule.
// The store additionally validates the payload hash and execution identity.
fn matches_request(
    rule: &ProcessRule,
    record: &process::ExecutionRecord,
    config: &ProcessRuntimeConfig,
    binding: Option<&CwdBinding>,
) -> bool {
    match (&rule.execution, &record.request) {
        (
            catalog::ProcessExecution::Start {
                argv,
                cwd,
                deadline_unix_ms,
                stop_grace_ms,
                scratch,
            },
            process::ExecutionRequest::Start(spec),
        ) => {
            spec.argv == *argv
                && binding.map_or_else(
                    || local_cwd_matches(cwd, &spec.cwd),
                    |admitted| admitted.cwd == spec.cwd,
                )
                && spec.deadline_unix_ms == *deadline_unix_ms
                && spec.stop_grace_ms == stop_grace_ms.unwrap_or(2000)
                && spec.scratch == *scratch
                && spec.io.is_none()
        }
        (
            catalog::ProcessExecution::Attach {
                pid,
                boot_id,
                start_ticks,
                deadline_unix_ms,
            },
            process::ExecutionRequest::Attach(spec),
        ) => {
            spec.process.pid == *pid
                && boot_id.as_ref().is_none_or(|v| v == &spec.process.boot_id)
                && start_ticks.is_none_or(|v| v == spec.process.start_ticks)
                && spec.deadline_unix_ms == *deadline_unix_ms
        }
        (
            catalog::ProcessExecution::RemoteStart {
                executor_ref,
                argv,
                cwd,
                deadline_unix_ms,
                stop_grace_ms,
            },
            process::ExecutionRequest::RemoteStart(spec),
        ) => {
            spec.executor.executor_ref == *executor_ref
                && spec.argv == *argv
                && spec.cwd.as_path() == Path::new(cwd)
                && spec.deadline_unix_ms == *deadline_unix_ms
                && spec.stop_grace_ms == stop_grace_ms.unwrap_or(2000)
                && config
                    .remote_executors
                    .iter()
                    .find(|e| e.executor_ref == *executor_ref)
                    == Some(&spec.executor)
        }
        _ => false,
    }
}

fn local_cwd_matches(admitted: &str, stored: &Path) -> bool {
    let path = Path::new(admitted);
    path == stored || path.canonicalize().is_ok_and(|resolved| resolved == stored)
}
