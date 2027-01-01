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
        extensions::call(identity, request, &self.policy, &capabilities(Harness::Codex), extensions::Source::Codex(&files, &self.messages)).await
    }
}

impl ApplicationPort for OwnerApp {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if matches!(routing::early(request.diagnostic_group(), &request), routing::EarlyRoute::CodexQuestion)
                && let catalog::Request::HumanRequest(op @ (catalog::HumanRequest::CodexListForPanel{..}|catalog::HumanRequest::CodexAnswerForPanel{..})) = request {
                return Some(match self.codex_question(identity,op) {
                    Ok(value)=>rmcp::model::CallToolResult::structured(value),
                    Err(code)=>rmcp::model::CallToolResult::structured_error(serde_json::json!({"code":code})),
                });
            }
            if matches!(routing::early(request.diagnostic_group(), &request), routing::EarlyRoute::HumanRequest)
                && let catalog::Request::HumanRequest(op @ (catalog::HumanRequest::Get { .. } | catalog::HumanRequest::ListForPanel { .. } | catalog::HumanRequest::DeliverKeptForPanel { .. } | catalog::HumanRequest::AnswerForPanel { .. })) = request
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
            if matches!(routing::early(request.diagnostic_group(), &request),
                routing::EarlyRoute::WaitProcess | routing::EarlyRoute::WaitAutomation)
                && let catalog::Request::Wait(catalog::Wait::Register {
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
            if matches!(routing::early(request.diagnostic_group(), &request), routing::EarlyRoute::Workflow) {
                return self.workflows.call(identity, request).await;
            }
            if matches!(routing::early(request.diagnostic_group(), &request), routing::EarlyRoute::Jobs) {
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
            if matches!(routing::early(request.diagnostic_group(), &request), routing::EarlyRoute::Archive)
                && let catalog::Request::Session(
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
            if matches!(routing::specialized(routing::SpecializedStage::Models, request.diagnostic_group(), &request), routing::SpecializedRoute::Handle)
                && let Some(result) = self.models.call(identity, &request, &self.policy).await {
                return Some(result);
            }
            if matches!(routing::specialized(routing::SpecializedStage::Extensions, request.diagnostic_group(), &request), routing::SpecializedRoute::Handle)
                && let Some(result) = self.extensions(identity, &request).await {
                return Some(result);
            }
            if matches!(
                routing::specialized(
                    routing::SpecializedStage::Export,
                    request.diagnostic_group(),
                    &request
                ),
                routing::SpecializedRoute::Handle
            ) {
                return self.export_call(identity, &request).await;
            }
            if matches!(routing::specialized(routing::SpecializedStage::NativeSearch, request.diagnostic_group(), &request), routing::SpecializedRoute::Handle)
                && let Some(result) = super::super::owner_reads::native_search(
                identity,
                &request,
                &self.policy,
                &self.workspace,
                |address, budget| {
                    let thread = self
                        .interrupt
                        .create
                        .native_control()
                        .read_search_thread(address, budget)?;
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
                |address, budget| {
                    self.interrupt
                        .create
                        .native_control()
                        .read_search_thread(address, budget)
                },
            ) {
                return Some(result);
            }
            if matches!(routing::specialized(routing::SpecializedStage::RegisteredList, request.diagnostic_group(), &request), routing::SpecializedRoute::Handle)
                && let Some(result) = super::super::owner_reads::codex_registered_list(
                identity,
                self.authority.caller_session(),
                &request,
                &self.policy,
                &self.messages,
            ) {
                return Some(process_wait_map(result, identity, self.process.as_deref()));
            }
            if matches!(routing::specialized(routing::SpecializedStage::Inventory, request.diagnostic_group(), &request), routing::SpecializedRoute::Handle)
                && let catalog::Request::Sessions(catalog::Sessions::Inventory {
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
            if matches!(routing::specialized(routing::SpecializedStage::Discovery, request.diagnostic_group(), &request), routing::SpecializedRoute::Handle)
                && let Some(result) = self.policy.discover_instance(
                identity,
                &request,
                Some(&herder::adapters::codex::control::declared_capabilities()),
                None,
            ) {
                return Some(result);
            }
            if matches!(routing::specialized(routing::SpecializedStage::Registration, request.diagnostic_group(), &request), routing::SpecializedRoute::Handle)
                && let Some(result) = super::super::owner_registration::call(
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
            if matches!(routing::specialized(routing::SpecializedStage::Create, request.diagnostic_group(), &request), routing::SpecializedRoute::Handle) {
                return self.create.call(identity, request).await;
            }
            if matches!(routing::specialized(routing::SpecializedStage::Deliver, request.diagnostic_group(), &request), routing::SpecializedRoute::Handle)
                && let catalog::Request::Deliver(operation) = request {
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
            if matches!(routing::specialized(routing::SpecializedStage::Autopilot, request.diagnostic_group(), &request), routing::SpecializedRoute::Handle) {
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
            if matches!(routing::final_route(request.diagnostic_group(), &request), routing::FinalRoute::Resource) {
                return match &self.resources {
                    Some(resources) => resources.call(identity, request).await,
                    None => Some(rmcp::model::CallToolResult::structured_error(
                        serde_json::json!({"code":"resource_runtime_not_configured","effect":"none"}),
                    )),
                };
            }
            let session = match routing::final_route(request.diagnostic_group(), &request) {
                routing::FinalRoute::ScopedMessages
                | routing::FinalRoute::ScopedConfigure
                | routing::FinalRoute::ScopedStop => match &request {
                    catalog::Request::Session(catalog::Session::Messages { session_ref, .. })
                    | catalog::Request::Configure(catalog::Configure::SetSession { session_ref, .. })
                    | catalog::Request::Stop(catalog::Stop::Stop { session_ref, .. }) =>
                        SessionRef(session_ref.clone()),
                    _ => unreachable!("pure route matches request shape"),
                },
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
