use super::*;
use super::run_query::RunListOptions;
use crate::application::automation_jobs::{Listed, may_be_archived};

impl WorkflowApplication {
    pub(super) fn list_runs(
        &self,
        identity: &ConnectionIdentity,
        workflow: Option<&str>,
        state: Option<&str>,
        limit: Option<u64>,
        options: RunListOptions,
    ) -> Result<Vec<Value>, &'static str> {
        let wanted = |job: &JobRecord| {
            job.kind == "workflow"
                && workflow.is_none_or(|name| {
                    job.metadata
                        .as_ref()
                        .and_then(|metadata| metadata["workflow"].as_str())
                        .map_or_else(
                            || {
                                job.request_key
                                    .split_once(':')
                                    .is_some_and(|(saved, _)| saved == name)
                            },
                            |saved| saved == name,
                        )
                })
                && state.is_none_or(|wanted| {
                    serde_json::to_value(&job.state)
                        .ok()
                        .and_then(|value| value.as_str().map(str::to_owned))
                        .as_deref()
                        == Some(wanted)
                })
                && self.caller_owns_job(identity, job)
                && self.authorize_exec_job(job).is_ok()
        };
        let runs = self
            .jobs
            .newest_in_time(
                if options.newest_by_creation { Newest::Created } else { Newest::Updated },
                limit.unwrap_or(100).min(500) as usize,
                |created, updated| options.includes(created, updated),
                may_be_archived(state),
                Listed { workflow, state },
                wanted,
            )
            .map_err(|_| "workflow_store_unavailable")?;
        Ok(runs.iter().map(|job| options.project(job)).collect())
    }
}

impl ApplicationPort for WorkflowApplication {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if !workflow_caller_allowed(native_exec::principal(identity), self.owner_principal()) {
                return Some(Self::error("unauthorized"));
            }
            match request {
                catalog::Request::Workflow(catalog::Workflow::Save {
                    instance_ref: _,
                    name,
                    source,
                    triggers,
                    expected_revision,
                    keep_days,
                }) => {
                    let (source, keep_days) = match save_request(source, keep_days, triggers.is_some()) {
                        Ok(SaveRequest::Source { source, keep_days }) => (source, keep_days),
                        Ok(SaveRequest::KindOnly(days)) => {
                            return Some(self.save_call(self.workflows.set_kind(&name, days, expected_revision)));
                        }
                        Err((code, message)) => return Some(Self::detailed_error(code, &message)),
                    };
                    let blocks = match self.blocks.list() {
                        Ok(blocks) => blocks,
                        Err(_) => return Some(Self::error("workflow_store_unavailable")),
                    };
                    let composed = compose_source(&blocks, &source);
                    if let Err(error) = validate_source(&composed) {
                        return Some(Self::detailed_error(
                            "workflow_compile_failed",
                            &error.to_string(),
                        ));
                    }
                    if WorkflowRepository::is_builtin_name(&name) {
                        return Some(Self::detailed_error(
                            "workflow_name_reserved",
                            &format!(
                                "names starting with `{BUILTIN_PREFIX}` belong to built-in definitions; save under another name"
                            ),
                        ));
                    }
                    Some(self.save_call(self.workflows.save_source_with_triggers(
                        &name, &source, expected_revision, triggers, keep_days,
                    )))
                }
                // Names only: sources are tens of KB and `get` returns one.
                catalog::Request::Workflow(catalog::Workflow::List { archived, .. }) => {
                    Some(self.list_call(archived.unwrap_or(false)))
                }
                catalog::Request::Workflow(catalog::Workflow::Get { name, .. }) => self
                    .workflows
                    .get(&name)
                    .ok()
                    .flatten()
                    .map(|workflow| CallToolResult::structured(json!({"workflow": workflow})))
                    .or(Some(Self::error("workflow_not_found"))),
                catalog::Request::Block(catalog::Block::Save {
                    name,
                    source,
                    signature,
                    ..
                }) => match self.blocks.save(BlockDefinition {
                    name,
                    source,
                    signature,
                }) {
                    Ok(block) => Some(CallToolResult::structured(json!({"block": block}))),
                    Err(error) => Some(Self::detailed_error(
                        "block_compile_failed",
                        &error.to_string(),
                    )),
                },
                catalog::Request::Block(catalog::Block::List { .. }) => self
                    .blocks
                    .list()
                    .ok()
                    .map(|blocks| CallToolResult::structured(json!({"blocks": blocks})))
                    .or(Some(Self::error("block_store_unavailable"))),
                catalog::Request::Block(catalog::Block::Get { name, .. }) => self
                    .blocks
                    .get(&name)
                    .ok()
                    .flatten()
                    .map(|block| CallToolResult::structured(json!({"block": block})))
                    .or(Some(Self::error("block_not_found"))),
                catalog::Request::Workflow(catalog::Workflow::Run {
                    instance_ref: _,
                    name,
                    args,
                    limits,
                    leader,
                    request_key,
                }) => {
                    let workflow = match self.workflows.get(&name) {
                        Ok(Some(workflow)) => workflow,
                        Ok(None) => return Some(Self::error("workflow_not_found")),
                        Err(_) => return Some(Self::error("workflow_store_unavailable")),
                    };
                    if let Err(error) = self.authorize_native_run() { return Some(CallToolResult::structured_error(json!(error))); }
                    let job = match self.workflows.admit_selected(workflow, None, |selected| {
                        self.admit_workflow_run_with_leader(selected.name, selected.source, args, limits.and_then(|limits| limits.cpu_ms), request_key, None, leader, identity.caller_session().map(|p|p.native_session_id.as_str()).or_else(||identity.declared_session()))
                    }).and_then(|job| job.ok_or("workflow_automation_disabled")) {
                        Ok(job) => job,
                        Err(code) => return Some(Self::error(code)),
                    };
                    if !self.caller_owns_job(identity, &job) { return Some(Self::error("unauthorized")); }
                    if let Err(error) = self.authorize_exec_job(&job) { return Some(CallToolResult::structured_error(json!(error))); }
                    // A manual run prolongs a temporary workflow and brings an archived one back; never refused.
                    let mut answer = json!({"run_id": job.id, "status": job.state});
                    if self.workflows.record_manual_use(&name).unwrap_or(false) {
                        answer["revived"] = json!(true);
                        answer["note"] = json!("This workflow was archived; the manual run brought it back to workflow_list.");
                    }
                    Some(CallToolResult::structured(answer))
                }
                catalog::Request::Workflow(catalog::Workflow::Status {
                    instance_ref: _,
                    run_id,
                }) => Some(match self.jobs.get(&run_id) {
                    Ok(Some(job)) => {
                        if !self.caller_owns_job(identity, &job) { return Some(Self::error("unauthorized")); }
                        if let Err(error) = self.authorize_exec_job(&job) { return Some(CallToolResult::structured_error(json!(error))); }
                        let executions = self.exec_status(&job);
                        let waits = job.metadata.as_ref().and_then(|m| m.get("armed_waits")).cloned().unwrap_or_else(|| json!([]));
                        let report = job.metadata.as_ref().and_then(|m| m["events"].as_array()).map(|events| last_report(events)).unwrap_or(Value::Null);
                        let artifacts = job.metadata.as_ref().and_then(|metadata| metadata["artifacts"].as_object())
                            .map(|artifacts| artifacts.values().map(|artifact| json!({
                                "id":artifact["id"], "title":artifact["title"], "bytes":artifact["bytes"], "primary":artifact["primary"]
                            })).collect::<Vec<_>>()).unwrap_or_default();
                        let mut run = run_view(&job);
                        if let Some(child) = super::run_view::only_child(job.result.as_ref(), job.metadata.as_ref()) {
                            run["child_session_ref"] = json!(child);
                        }
                        let named = super::run_view::named_ask_sessions(job.result.as_ref(), job.metadata.as_ref());
                        if named.as_object().is_some_and(|sessions| !sessions.is_empty()) {
                            run["named_ask_sessions"] = named;
                        }
                        run["armed_waits"] = waits;
                        run["executions"] = json!(executions);
                        run["last_report"] = report;
                        run["artifacts"] = json!(artifacts);
                        run["waiting_for"] = waiting_for(&job);
                        CallToolResult::structured(json!({"run": run}))
                    }
                    Ok(None) => Self::error("workflow_run_not_found"),
                    Err(_) => Self::error("workflow_store_unavailable"),
                }),
                catalog::Request::Workflow(catalog::Workflow::Artifact {
                    run_id, id, ..
                }) => {
                    if let Err(error) = self.authorize_run_access(identity, &run_id) {
                        return Some(error);
                    }
                    Some(match self.artifact_content(&run_id, &id) {
                        Ok(artifact) => CallToolResult::structured(artifact),
                        Err(code) => Self::error(code),
                    })
                },
                catalog::Request::Workflow(catalog::Workflow::Resume {
                    run_id,
                    source,
                    rerun,
                    reconciliation,
                    ..
                }) => {
                    if let Err(error) = self.authorize_run_access(identity, &run_id) {
                        return Some(error);
                    }
                    match self
                    .resume_run_with_resolution(
                        &run_id,
                        source.unwrap_or(catalog::WorkflowResumeSource::Same),
                        &rerun,
                        reconciliation.as_ref(),
                        native_exec::principal(identity),
                    )
                    .await
                {
                    Ok(job) => Some(CallToolResult::structured(
                        json!({"run_id":job.id,"status":job.state}),
                    )),
                    Err(code) => Some(Self::error(code)),
                    }
                },
                catalog::Request::Workflow(catalog::Workflow::Answer {
                    run_id,
                    question_id,
                    text,
                    ..
                }) => {
                    if let Err(error) = self.authorize_run_access(identity, &run_id) { return Some(error); }
                    Some(match self.answer_question(&run_id, &question_id, &text).await {
                        Ok(job) => CallToolResult::structured(json!({"run": job})),
                        Err(code) => Self::error(code),
                    })
                },
                catalog::Request::Workflow(catalog::Workflow::Cancel { run_id, .. }) => {
                    if let Err(error) = self.authorize_run_access(identity, &run_id) { return Some(error); }
                    match self.jobs.cancel(&run_id) {
                        Ok(Some(job)) => {
                            if job.state == JobState::Cancelling { self.abort(&run_id); }
                            Some(CallToolResult::structured(json!({"run":run_view(&job)})))
                        }
                        Ok(None) => Some(Self::error("workflow_run_not_found")),
                        Err(error) => Some(CallToolResult::structured_error(json!({
                            "code":"workflow_store_unavailable",
                            "effect":if crate::application::automation_jobs::publication_unconfirmed(&error) { "unknown" } else { "none" }
                        }))),
                    }
                },
                catalog::Request::Workflow(catalog::Workflow::Trigger { event, .. }) => {
                    match self.trigger_event(&event) {
                        Ok(runs) => Some(CallToolResult::structured(json!({
                            "runs":runs.iter().map(run_view).collect::<Vec<_>>()
                        }))),
                        Err(code) => Some(Self::error(code)),
                    }
                }
                catalog::Request::Workflow(catalog::Workflow::Delete {
                    name, revision, ..
                }) => match self.workflows.delete(&name, revision) {
                    Ok(workflow) => Some(CallToolResult::structured(json!({"workflow":workflow}))),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        Some(Self::error("workflow_not_found"))
                    }
                    Err(error) if error.kind() == io::ErrorKind::InvalidInput => Some(
                        Self::detailed_error("workflow_revision_conflict", &error.to_string()),
                    ),
                    Err(_) => Some(Self::error("workflow_store_unavailable")),
                },
                catalog::Request::Workflow(catalog::Workflow::Revisions { name, .. }) => self
                    .workflows
                    .revisions(&name)
                    .ok()
                    .map(|revisions| CallToolResult::structured(json!({"revisions":revisions})))
                    .or(Some(Self::error("workflow_store_unavailable"))),
                catalog::Request::Workflow(catalog::Workflow::Runs {
                    name, state, limit, updated_since_ms, updated_until_ms, created_since_ms,
                    newest_by_creation, view, ..
                }) => match self.list_runs(identity, name.as_deref(), state.as_deref(), limit, RunListOptions {
                    updated_since_ms, updated_until_ms, created_since_ms,
                    newest_by_creation: newest_by_creation.unwrap_or(false), view,
                }) {
                    Ok(runs) => Some(CallToolResult::structured(json!({"runs":runs}))),
                    Err(code) => Some(Self::error(code)),
                },
                catalog::Request::Workflow(catalog::Workflow::Automations { name, .. }) => {
                    Some(self.automations_call(name.as_deref()))
                }
                catalog::Request::Workflow(catalog::Workflow::AutomationUpdate {
                    automation_ref,
                    revision,
                    enabled,
                    ..
                }) => match self
                    .workflows
                    .set_automation(&automation_ref, revision, enabled)
                {
                    Ok(automation) => {
                        Some(CallToolResult::structured(json!({"automation":automation})))
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        Some(Self::error("workflow_automation_not_found"))
                    }
                    Err(error) if error.kind() == io::ErrorKind::InvalidInput => Some(
                        Self::detailed_error(
                            "workflow_automation_revision_conflict",
                            &error.to_string(),
                        ),
                    ),
                    Err(_) => Some(Self::error("workflow_store_unavailable")),
                },
                catalog::Request::Workflow(catalog::Workflow::StateList { name, .. }) => self
                    .workflows
                    .list_state(&name)
                    .ok()
                    .map(|state| CallToolResult::structured(json!({"state":state})))
                    .or(Some(Self::error("workflow_store_unavailable"))),
                catalog::Request::Workflow(catalog::Workflow::StateSet {
                    name,
                    key,
                    value,
                    secret,
                    metadata,
                    revision,
                    request_key,
                    ..
                }) => {
                    let record_receipt = request_key.is_some();
                    let writer_key = request_key.unwrap_or_else(|| {
                        format!(
                            "api:{}",
                            digest(
                                serde_json::to_string(&(&name, &key, &value, secret, &metadata, revision))
                                    .expect("state input serializes")
                                    .as_bytes()
                            )
                        )
                    });
                    match self.workflows.set_state_for_revision(
                        &name,
                        &key,
                        value,
                        secret,
                        metadata,
                        revision,
                        None,
                        &writer_key,
                        None,
                        record_receipt,
                    ) {
                        Ok(state) => Some(CallToolResult::structured(json!({"state":state}))),
                        Err(error) if error.kind() == io::ErrorKind::InvalidInput => Some(
                            Self::detailed_error(
                                "workflow_state_revision_conflict",
                                &error.to_string(),
                            ),
                        ),
                        Err(_) => Some(Self::error("workflow_store_unavailable")),
                    }
                }
                catalog::Request::Workflow(catalog::Workflow::StateDelete {
                    name,
                    key,
                    revision,
                    ..
                }) => match self.workflows.delete_state(&name, &key, revision) {
                    Ok(state) => Some(CallToolResult::structured(json!({"state":state}))),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        Some(Self::error("workflow_state_not_found"))
                    }
                    Err(error) if error.kind() == io::ErrorKind::InvalidInput => Some(
                        Self::detailed_error(
                            "workflow_state_revision_conflict",
                            &error.to_string(),
                        ),
                    ),
                    Err(_) => Some(Self::error("workflow_store_unavailable")),
                },
                catalog::Request::Workflow(catalog::Workflow::Graph {
                    name, run_id, ..
                }) => match (name, run_id) {
                    (Some(name), None) => self
                        .workflows
                        .get(&name)
                        .ok()
                        .flatten()
                        .map(|workflow| {
                            CallToolResult::structured(json!({
                                "graph":definition_graph(
                                    &workflow.name,
                                    workflow.revision,
                                    &workflow.source
                                )
                            }))
                        })
                        .or(Some(Self::error("workflow_not_found"))),
                    (None, Some(run_id)) => self
                        .jobs
                        .get(&run_id)
                        .ok()
                        .flatten()
                        .filter(|run| run.kind == "workflow")
                        .map(|run| {
                            if !self.caller_owns_job(identity, &run) { return Self::error("unauthorized"); }
                            if let Err(error) = self.authorize_exec_job(&run) {
                                return CallToolResult::structured_error(json!(error));
                            }
                            CallToolResult::structured(json!({"graph":execution_graph(&run)}))
                        })
                        .or(Some(Self::error("workflow_run_not_found"))),
                    _ => Some(Self::error("workflow_graph_target_required")),
                },
                catalog::Request::Workflow(catalog::Workflow::VerifiedCodeRabbit {
                    repository_id, comment_id, delivery, args,
                }) => {
                    #[cfg(not(target_os = "linux"))]
                    let result: Result<JobRecord, _> = {
                        let _ = (repository_id, comment_id, delivery, args);
                        Err("coderabbit_isolated_repair_disabled")
                    };
                    #[cfg(target_os = "linux")]
                    let result = self.admit_finding(repository_id, comment_id, delivery, args);
                    match result {
                        Ok(job) => Some(CallToolResult::structured(json!({"run_id": job.id, "status": job.state}))),
                        Err(code) => Some(Self::error(code)),
                    }
                }
                catalog::Request::Wait(_) => Some(Self::error("wait_runtime_not_connected")),
                _ => None,
            }
        })
    }
}
