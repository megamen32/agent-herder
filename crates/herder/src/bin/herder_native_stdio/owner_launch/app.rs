use super::*;
use super::super::owner_policy::extensions;
use serde_json::Value;

pub(crate) struct OwnerApp {
    pub(crate) models: super::super::owner_policy::models::Reader,
    pub(crate) quota_config: QuotaConfigReader,
    pub(crate) workspace: std::path::PathBuf,
    pub(crate) code_home: std::path::PathBuf,
    pub(crate) metadata_inventory_home: Option<std::path::PathBuf>,
    pub(crate) authority: Arc<ScopedAuthority>,
    pub(crate) instance: InstanceRef,
    pub(crate) grants: Vec<Grant>,
    pub(crate) policy: Arc<OwnerPolicy>,
    pub(crate) messages: Arc<Mutex<CodexReader>>,
    pub(crate) index_observation: IndexObservationSlot,
    pub(crate) reader: Arc<OwnerNativeReader>,
    pub(crate) create: Arc<dyn ApplicationPort>,
    pub(crate) deliver: Arc<dyn ApplicationPort>,
    pub(crate) resources: Option<Arc<dyn ApplicationPort>>,
    pub(crate) interrupt: Arc<Control>,
    pub(crate) waits: Arc<WaitAutomationApplication>,
    pub(crate) process: Option<Arc<ProcessAutomationApplication>>,
    pub(crate) autopilot: Option<Arc<SessionAutopilot>>,
    pub(crate) workflows: Arc<WorkflowApplication>,
}
impl OwnerApp {
    /// Codex keeps MCP servers and skills only in its files: `CODEX_HOME` and the project's.
    async fn extensions(&self, identity: &ConnectionIdentity, request: &catalog::Request) -> Option<rmcp::model::CallToolResult> {
        use herder::adapters::harness_files::{FileHarness, Harness, capabilities};
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
        let files = FileHarness::codex(self.code_home.clone(), home);
        extensions::call(identity, request, &self.policy, &capabilities(Harness::Codex), extensions::Source::Files(&files)).await
    }
}

impl ApplicationPort for OwnerApp {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if let catalog::Request::HumanRequest(op @ (catalog::HumanRequest::CodexListForPanel{..}|catalog::HumanRequest::CodexAnswerForPanel{..})) = request {
                return Some(match self.codex_question(identity,op) {
                    Ok(value)=>rmcp::model::CallToolResult::structured(value),
                    Err(code)=>rmcp::model::CallToolResult::structured_error(serde_json::json!({"code":code})),
                });
            }
            if let catalog::Request::HumanRequest(op @ (catalog::HumanRequest::Get { .. } | catalog::HumanRequest::ListForPanel { .. } | catalog::HumanRequest::DeliverKeptForPanel { .. } | catalog::HumanRequest::AnswerForPanel { .. })) = request
            {
                return Some(
                    super::super::owner_opencode::human_request::call(
                        identity,
                        op,
                        &self.policy,
                        &self.authority,
                        SendMode::Start,
                        self.deliver.as_ref(),
                        self.reader.as_ref(),
                    )
                    .await,
                );
            }
            let mut request = request.into_owner_read();
            if let Some(result) =
                super::super::owner_reads::indexed_call(identity, &request, &self.policy, &self.instance)
            {
                return Some(result);
            }
            if let catalog::Request::Session(catalog::Session::Messages { session_ref, .. }) =
                &mut request
            {
                match super::super::owner_reads::authorize_reference(
                    identity,
                    &self.policy,
                    &self.instance,
                    session_ref,
                ) {
                    Ok((canonical, _, _)) => *session_ref = canonical.0,
                    Err(code) => {
                        return Some(rmcp::model::CallToolResult::structured_error(
                            serde_json::json!({"code":code,"effect":"none"}),
                        ));
                    }
                }
            }
            if let catalog::Request::Wait(catalog::Wait::Register {
                session_ref,
                request_key,
                kind,
                wake_message,
            }) = &request
            {
                let automation =
                    wait_registration_automation(session_ref, request_key, kind, wake_message);
                if matches!(kind, catalog::WaitKind::Process { .. }) {
                    return match &self.process {
                        Some(process) => process.call(identity, automation).await,
                        None => Some(rmcp::model::CallToolResult::structured_error(
                            serde_json::json!({"code":"process_runtime_not_configured","effect":"none"}),
                        )),
                    };
                }
                return self.waits.call(identity, automation).await;
            }
            if matches!(
                &request,
                catalog::Request::Workflow(_) | catalog::Request::Block(_)
            ) {
                return self.workflows.call(identity, request).await;
            }
            if matches!(
                &request,
                catalog::Request::JobList(_)
                    | catalog::Request::JobGet(_)
                    | catalog::Request::JobCancel(_)
            ) {
                if !matches!(identity.caller(), Caller::Principal(p) if p.id == self.policy.principal)
                {
                    return Some(rmcp::model::CallToolResult::structured_error(
                        serde_json::json!({"code":"unauthorized","effect":"none"}),
                    ));
                }
                let path = JobRegistry::owner_path(
                    &self.policy.db,
                    &self.policy.principal.0,
                    &self.instance.node.0,
                    &self.instance.instance_id,
                );
                let list_limit = match &request {
                    catalog::Request::JobList(input) => Some(herder::application::automation_jobs::listed(input.limit)),
                    _ => None,
                };
                let workflow_response = self
                    .workflows
                    .call_jobs(identity, request.clone())
                    .await?;
                let workflow_value = workflow_response.structured_content.as_ref();
                if !matches!(&request, catalog::Request::JobList(_)) {
                    // A miss alone permits routing to the legacy owner registry.
                    // Denial, corruption and an actual workflow stay authoritative.
                    if !workflow_value.is_some_and(|value| value["code"] == "job_not_found") {
                        return Some(workflow_response);
                    }
                } else if workflow_response.is_error == Some(true) {
                    return Some(workflow_response);
                }
                return match JobRegistry::open(path) {
                    Ok(jobs) => {
                        let response = jobs.call(identity, request).await?;
                        if let Some(limit) = list_limit
                            && response.is_error != Some(true)
                            && let (Some(owner), Some(workflows)) =
                                (response.structured_content.as_ref(), workflow_value)
                        {
                            return Some(rmcp::model::CallToolResult::structured(
                                serde_json::json!({
                                    "jobs": combined_job_list(&owner["jobs"], &workflows["jobs"], limit)
                                }),
                            ));
                        }
                        Some(response)
                    }
                    Err(_) => Some(rmcp::model::CallToolResult::structured_error(
                        serde_json::json!({"code":"job_store_unavailable","effect":"none"}),
                    )),
                };
            }
            if let catalog::Request::Session(
                catalog::Session::Archive {
                    session_ref,
                    request_key,
                }
                | catalog::Session::Unarchive {
                    session_ref,
                    request_key,
                },
            ) = &request
            {
                let archived = matches!(
                    &request,
                    catalog::Request::Session(catalog::Session::Archive { .. })
                );
                let session = SessionRef(session_ref.clone());
                let Caller::Principal(principal) = identity.caller() else {
                    return Some(rmcp::model::CallToolResult::structured_error(
                        serde_json::json!({"code":"unauthorized","effect":"none"}),
                    ));
                };
                let mut grants = self.grants.clone();
                for grant in [
                    self.policy
                        .session_read_grant(&principal.id, &self.instance, &session),
                    self.policy
                        .session_write_grant(&principal.id, &self.instance, &session),
                ] {
                    match grant {
                        Ok(Some(grant)) => grants.push(grant),
                        Ok(None) => {}
                        Err(_) => {
                            return Some(rmcp::model::CallToolResult::structured_error(
                                serde_json::json!({"code":"policy_unavailable","effect":"none"}),
                            ));
                        }
                    }
                }
                let result = self.authority.set_archived(
                    identity,
                    &grants,
                    &session,
                    &self.instance,
                    request_key,
                    archived,
                    |id| {
                        self.interrupt
                            .create
                            .native_control()
                            .set_thread_archived(id, archived)
                    },
                );
                return Some(match result {
                    Ok(value) if value["effect"] == "confirmed" => {
                        rmcp::model::CallToolResult::structured(value)
                    }
                    Ok(value) => rmcp::model::CallToolResult::structured_error(value),
                    Err(_) => rmcp::model::CallToolResult::structured_error(
                        serde_json::json!({"code":"archive_unavailable","effect":"unknown"}),
                    ),
                });
            }
            if let Some(result) = self.models.call(identity, &request, &self.policy).await {
                return Some(result);
            }
            if let Some(result) = self.extensions(identity, &request).await {
                return Some(result);
            }
            if let catalog::Request::Export(catalog::Export::Export {
                session_ref,
                format,
                options,
            }) = &request
            {
                use rmcp::model::CallToolResult;
                use serde_json::json;
                let exported = (|| {
                    super::super::transcript_archive::validate(options)?;
                    if options
                        .host_id
                        .as_deref()
                        .is_some_and(|host| host != self.instance.node.0)
                    {
                        return Err("owner_profile_mismatch");
                    }
                    let (canonical, address, _) = super::super::owner_reads::authorize_reference(
                        identity,
                        &self.policy,
                        &self.instance,
                        session_ref,
                    )?;
                    if *format == catalog::ExportFormat::Common {
                        return Err("unsupported_format");
                    }
                    let index_revision = super::super::owner_reads::observation_revision(
                        identity,
                        &self.policy,
                        &canonical,
                    )
                    .ok();
                    let thread = self
                        .interrupt
                        .create
                        .native_control()
                        .read_snapshot_thread(&address)
                        .map_err(|_| "owner_read_unavailable")?;
                    let path =
                        std::path::Path::new(thread["path"].as_str().ok_or("rollout_unavailable")?);
                    let bytes = super::super::transcript_archive::rollout(
                        &self.code_home,
                        path,
                        &address.native_session_id,
                    )
                    .map_err(|_| "rollout_unavailable")?;
                    let status = match thread["status"]["type"].as_str() {
                        Some("active")
                            if thread["status"]["activeFlags"].as_array().is_some_and(
                                |flags| {
                                    flags.iter().any(|v| {
                                        v == "waitingOnApproval" || v == "waitingOnUserInput"
                                    })
                                },
                            ) =>
                        {
                            "needs_input"
                        }
                        Some("active") => "running",
                        Some("idle") => "idle",
                        Some("systemError") if options.observation_only => "failed",
                        Some("systemError") => "stopped",
                        _ => "unknown",
                    };
                    let raw = json!({"lineage":super::super::owner_reads::export_lineage(identity,&self.policy,&canonical)?,"source":{"kind":"native-file","location":path,"format":"jsonl"},"complete":true,"timestampCoverage":"native","currentTask":thread["currentTask"],"lastActivityAt":thread["updatedAt"].as_i64().and_then(|s|s.checked_mul(1000))});
                    let mut result = super::super::transcript_archive::Archive {
                        workspace: &self.workspace,
                        harness: &self.policy.harness,
                        host: &self.instance.node.0,
                        id: &address.native_session_id,
                        session_ref: &canonical.0,
                    }
                    .save(&bytes, &raw, status, options)?;
                    if !options.observation_only && let Some(expected) = &index_revision {
                        super::super::owner_reads::observe_transcript_at(identity, &self.policy, &canonical, &bytes, true, expected);
                    }
                    if options.observation_only {
                        result["ownerCwd"] = thread["cwd"].clone();
                    }
                    Ok(result)
                })();
                return Some(match exported {
                    Ok(value) if value.get("code").is_some() => {
                        CallToolResult::structured_error(value)
                    }
                    Ok(mut value) if options.observation_only => {
                        let saved = value["provider"].as_str().map(str::to_owned);
                        let cwd = value
                            .as_object_mut()
                            .and_then(|v| v.remove("ownerCwd"))
                            .and_then(|v| v.as_str().map(std::path::PathBuf::from))
                            .unwrap_or_else(|| self.workspace.clone());
                        let model = value["model"].as_str().unwrap_or("");
                        let (provider, origin) = self
                            .quota_config
                            .route(saved.clone(), cwd)
                            .await
                            .unwrap_or_else(|| {
                                (
                                    saved
                                        .filter(|p| !profiles::BUILTIN_PROVIDERS.contains(&p.as_str()))
                                        .unwrap_or_default(),
                                    None,
                                )
                            });
                        value["interfaceQuota"] = herder::application::interface_quota::snapshot(
                            &provider,
                            model,
                            origin,
                            Some(self.code_home.clone()),
                        )
                        .await;
                        CallToolResult::structured(value)
                    }
                    Ok(value) => CallToolResult::structured(value),
                    Err(code) => CallToolResult::structured_error(
                        json!({"code":code,"host":self.instance.node.0}),
                    ),
                });
            }
            if let Some(result) = super::super::owner_reads::native_search(
                identity,
                &request,
                &self.policy,
                &self.workspace,
                |address| {
                    let thread = self
                        .interrupt
                        .create
                        .native_control()
                        .read_snapshot_thread(address)?;
                    let path = Path::new(
                        thread["path"]
                            .as_str()
                            .ok_or_else(|| ReadError("rollout unavailable".into()))?,
                    );
                    let bytes = super::super::transcript_archive::rollout(
                        &self.code_home,
                        path,
                        &address.native_session_id,
                    )
                    .map_err(|_| ReadError("rollout unavailable".into()))?;
                    Ok((bytes, "jsonl"))
                },
                |address| {
                    self.interrupt
                        .create
                        .native_control()
                        .read_snapshot_thread(address)
                },
            ) {
                return Some(result);
            }
            if let Some(result) = super::super::owner_reads::codex_registered_list(
                identity,
                self.authority.caller_session(),
                &request,
                &self.policy,
                &self.messages,
            ) {
                return Some(result);
            }
            if let catalog::Request::Sessions(catalog::Sessions::Inventory {
                node_ref,
                instance_ref,
                cwd,
                cursor,
                limit,
                updated_since_ms,
                archived,
            }) = &request
            {
                return Some(super::super::owner_codex_inventory::list(
                    identity,
                    &self.policy,
                    self.metadata_inventory_home.as_deref(),
                    &self.messages,
                    node_ref,
                    instance_ref,
                    cwd.as_deref(),
                    cursor.as_deref(),
                    *limit,
                    *updated_since_ms,
                    *archived,
                ));
            }
            if let Some(result) = self.policy.discover_instance(
                identity,
                &request,
                Some(&herder::adapters::codex::control::declared_capabilities()),
                None,
            ) {
                return Some(result);
            }
            if let Some(result) = super::super::owner_registration::call(
                identity,
                &request,
                self.interrupt.as_ref(),
                &self.policy,
                &self.instance,
                &self.authority,
                &self.grants,
            ) {
                return Some(result);
            }
            if matches!(&request, catalog::Request::Create(_)) {
                return self.create.call(identity, request).await;
            }
            if let catalog::Request::Deliver(operation) = request {
                return super::super::owner_opencode::deliver_to_owner(
                    identity,
                    operation,
                    &self.policy,
                    SendMode::Start,
                    &self.waits,
                    self.deliver.as_ref(),
                )
                .await;
            }
            if let Some(pilot) = &self.autopilot {
                if let Some(result) = pilot.call(identity, request.clone()).await {
                    return Some(result);
                }
            } else if matches!(
                &request,
                catalog::Request::Automation(catalog::Automation::Create {
                    rule: catalog::AutomationRule::Autopilot { .. },
                    ..
                })
            ) {
                return Some(rmcp::model::CallToolResult::structured_error(
                    serde_json::json!({"code":"autopilot_not_configured","effect":"none"}),
                ));
            }
            if let Some(mut result) = call_waits_and_process(
                identity,
                request.clone(),
                self.waits.as_ref(),
                self.process
                    .as_ref()
                    .map(|process| process.as_ref() as &dyn ApplicationPort),
            )
            .await
            {
                if let (
                    Some(pilot),
                    catalog::Request::Automation(catalog::Automation::List { session_ref, .. }),
                ) = (&self.autopilot, &request)
                    && result.is_error != Some(true)
                    && let Some(rows) = result
                        .structured_content
                        .as_mut()
                        .and_then(|v| v["rules"].as_array_mut())
                {
                    match pilot.list(identity, session_ref.as_deref()) {
                        Ok(extra) => rows.extend(extra),
                        Err(code) => {
                            return Some(rmcp::model::CallToolResult::structured_error(
                                serde_json::json!({"code":code,"effect":"none"}),
                            ));
                        }
                    }
                    return Some(rmcp::model::CallToolResult::structured(
                        result.structured_content.take().unwrap(),
                    ));
                }
                return Some(result);
            }
            if matches!(&request, catalog::Request::Resource(_)) {
                return match &self.resources {
                    Some(resources) => resources.call(identity, request).await,
                    None => Some(rmcp::model::CallToolResult::structured_error(
                        serde_json::json!({"code":"resource_runtime_not_configured","effect":"none"}),
                    )),
                };
            }
            let session = match &request {
                catalog::Request::Session(catalog::Session::Messages { session_ref, .. })
                | catalog::Request::Configure(catalog::Configure::SetSession {
                    session_ref, ..
                })
                | catalog::Request::Stop(catalog::Stop::Stop { session_ref, .. }) => {
                    SessionRef(session_ref.clone())
                }
                _ => return None,
            };
            let Caller::Principal(principal) = identity.caller() else {
                return Some(rmcp::model::CallToolResult::structured_error(
                    serde_json::json!({"code":"unauthorized","effect":"none"}),
                ));
            };
            let mut grants = self.grants.clone();
            for action in [Action::Read, Action::Write] {
                let grant = match action {
                    Action::Read => {
                        self.policy
                            .session_read_grant(&principal.id, &self.instance, &session)
                    }
                    _ => self
                        .policy
                        .session_write_grant(&principal.id, &self.instance, &session),
                };
                match grant {
                    Ok(Some(g)) => grants.push(g),
                    Ok(None) => {}
                    Err(_) => {
                        return Some(rmcp::model::CallToolResult::structured_error(
                            serde_json::json!({"code":"policy_unavailable","effect":"none"}),
                        ));
                    }
                }
            }
            let make_authority = || {
                ScopedAuthority::new(
                    self.policy.db.clone(),
                    self.policy.gate.clone(),
                    self.policy.generation.clone(),
                )
            };
            match &request {
                catalog::Request::Configure(catalog::Configure::SetSession {
                    settings, ..
                }) => {
                    let result = self.authority.update_codex_defaults(
                        identity,
                        &grants,
                        &session,
                        &self.instance,
                        self.interrupt.create.native_control(),
                        settings,
                    );
                    Some(match result {
                        Ok(value) => rmcp::model::CallToolResult::structured(value),
                        Err(error) => rmcp::model::CallToolResult::structured_error(error),
                    })
                }
                catalog::Request::Session(_) => match make_authority() {
                    Ok(a) => {
                        ScopedReadApplication::new(
                            a,
                            self.instance.clone(),
                            grants,
                            SharedRead(self.messages.clone()),
                        )
                        .with_index_observation_slot(self.index_observation.clone())
                        .call(identity, request)
                        .await
                    }
                    Err(_) => None,
                },
                catalog::Request::Stop(_) => match make_authority() {
                    Ok(a) => {
                        ScopedStopApplication::new_with_interrupt(
                            a,
                            self.instance.clone(),
                            grants,
                            self.interrupt.clone(),
                        )
                        .call(identity, request)
                        .await
                    }
                    Err(_) => None,
                },
                _ => None,
            }
        })
    }
}


impl OwnerApp {
    fn codex_question(&self,identity:&ConnectionIdentity,op:catalog::HumanRequest)->Result<Value,&'static str> {
        use catalog::HumanRequest::*;
        use serde_json::json;
        let Caller::Principal(principal)=identity.caller() else {return Err("unauthorized");};
        let (instance_ref,host_id,harness)=match &op {
            CodexListForPanel{instance_ref,host_id,harness}|CodexAnswerForPanel{instance_ref,host_id,harness,..}=>(instance_ref,host_id,harness),
            _=>return Err("unsupported"),
        };
        if principal.id!=self.policy.principal || instance_ref!=&self.instance.instance_id ||
            host_id!=&self.instance.node.0 || harness!=&self.policy.harness || harness!=profiles::THREAD_OWNER {return Err("unauthorized");}
        let control=self.interrupt.create.native_control();
        match op {
            CodexListForPanel{host_id,harness,..}=>{
                let mut questions=Vec::new();
                for mut row in control.pending_user_input()? {
                    let Some(thread)=row["thread_id"].as_str().map(str::to_owned) else {continue;};
                    let Ok((_,address,_))=super::super::owner_reads::authorize_reference(identity,&self.policy,&self.instance,&thread) else {continue;};
                    if address.instance!=self.instance || address.native_session_id!=thread {continue;}
                    row.as_object_mut().expect("typed row").remove("thread_id");
                    row["session"]=json!({"hostId":host_id,"harness":harness,"nativeSessionId":thread});
                    questions.push(row);
                }
                Ok(json!({"questions":questions,"partial":false}))
            }
            CodexAnswerForPanel{session_ref,native_session_id,id,answers,..}=>{
                let session=SessionRef(session_ref);
                let read=self.policy.session_read_grant(&principal.id,&self.instance,&session).map_err(|_|"scope_unavailable")?.ok_or("unauthorized")?;
                let write=self.policy.session_write_grant(&principal.id,&self.instance,&session).map_err(|_|"scope_unavailable")?.ok_or("unauthorized")?;
                let grants=[read];
                let (address,generation)=self.authority.resolve_session_read(identity,&grants,&session,&self.instance).map_err(|_|"unauthorized")?;
                if address.instance!=self.instance || address.native_session_id!=native_session_id || generation!=self.policy.generation {return Err("unauthorized");}
                self.authority.resolve_session(identity,&[write],&session,&self.instance).map_err(|_|"unauthorized")?;
                if self.authority.human_stop_held(identity,&grants,&session,&self.instance).map_err(|_|"scope_unavailable")? {return Err("human_stop_held");}
                match control.answer_user_input(&address,&id,&answers) {
                    Ok(true)=>Ok(json!({"status":"resolved"})),
                    Ok(false)|Err("codex_question_submission_unconfirmed")=>Ok(json!({"status":"submitted_unconfirmed"})),
                    Err(code)=>Err(code),
                }
            }
            _=>Err("unsupported"),
        }
    }
}
