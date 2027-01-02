//! Application port router for the trusted OpenCode owner.
use super::super::owner_enroll::profiles::profile;
use super::bound::merge_wait_status;
use super::deliver::{deliver_to_owner, zcode_queue_request};
use super::super::registry_archive::{self, Route};
use super::*;
use herder::{
    application::automation_jobs::JobRegistry,
    application::scoped_stop::{
        ScopedAuthority, create_prompt::FreshSessionGrantPolicy, mcp_read::ScopedReadApplication,
        mcp_stop::ScopedStopApplication,
    },
    auth::identity::{Action, Caller, ConnectionIdentity},
    domain::address::SessionRef,
    mcp::{
        catalog::{self},
        transport::{ApplicationFuture, ApplicationPort},
    },
};

impl ApplicationPort for App {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if let catalog::Request::HumanRequest(op) = request {
                if matches!(&op,catalog::HumanRequest::ClaudeListForPanel{..}|catalog::HumanRequest::ClaudeAnswerForPanel{..}){
                    return Some(match self.claude_question(identity,op){
                        Ok(value)=>rmcp::model::CallToolResult::structured(value),
                        Err(code)=>rmcp::model::CallToolResult::structured_error(serde_json::json!({"code":code})),
                    });
                }
                return Some(
                    human_request::call(
                        identity,
                        op,
                        &self.policy,
                        &self.authority,
                        self.delivery_mode,
                        self.deliver.as_ref(),
                        self.adapter.as_ref(),
                    )
                    .await,
                );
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
                return match JobRegistry::open(path) {
                    Ok(jobs) => jobs.call(identity, request).await,
                    Err(_) => Some(rmcp::model::CallToolResult::structured_error(
                        serde_json::json!({"code":"job_store_unavailable","effect":"none"}),
                    )),
                };
            }
            if profile(&self.harness).task_index
                && let catalog::Request::Session(catalog::Session::Status { session_ref, .. }) =
                    &request
            {
                return Some(
                    super::super::owner_zcode::status(
                        identity,
                        &self.policy,
                        self.zcode_store.as_ref(),
                        self.native_queue.as_ref(),
                        session_ref,
                    )
                    .await,
                );
            }
            let request = request.into_owner_read();
            let request = match request {
                catalog::Request::Wait(catalog::Wait::Register {
                    session_ref,
                    request_key,
                    kind,
                    wake_message,
                }) => super::super::owner_launch::wait_registration_automation(
                    &session_ref,
                    &request_key,
                    &kind,
                    &wake_message,
                ),
                request => request,
            };
            if profile(&self.harness).task_index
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
                return Some(super::super::owner_zcode::inventory(
                    identity,
                    &self.policy,
                    self.zcode_store.as_ref(),
                    node_ref,
                    instance_ref,
                    cwd.as_deref(),
                    cursor.as_deref(),
                    *limit,
                    *archived,
                    *updated_since_ms,
                ));
            }
            if profile(&self.harness).web_inventory
                && let Some(result) = super::super::owner_claude::inventory(
                    identity,
                    &self.policy,
                    &self.adapter,
                    &request,
                )
            {
                return Some(result);
            }
            if let Some(result) = self.models.call(identity, &request, &self.policy).await {
                return Some(result);
            }
            let (extension_caps, extension_source) = match &self.extension_files {
                Some(files) => (
                    std::sync::Arc::new(herder::adapters::harness_files::capabilities(files.harness)),
                    super::super::owner_policy::extensions::Source::Files(files),
                ),
                None => (
                    self.adapter.capabilities(),
                    super::super::owner_policy::extensions::Source::Ahap(&self.adapter, self.claude_hooks.as_ref()),
                ),
            };
            if let Some(result) = super::super::owner_policy::extensions::call(
                identity,
                &request,
                &self.policy,
                &extension_caps,
                extension_source,
            )
            .await
            {
                return Some(result);
            }
            if let Some(op) = zcode_queue_request(&request) {
                return Some(
                    super::super::owner_zcode::call(
                        &op,
                        identity,
                        &self.policy,
                        &self.authority,
                        self.native_queue.as_ref(),
                    )
                    .await,
                );
            }
            if matches!(&request, catalog::Request::Discover(
                catalog::Discover::Nodes {} | catalog::Discover::Instances { .. }
            )) {
                let runner = self.adapter.runner_executable();
                let capabilities = self.adapter.capabilities();
                let legacy = self.native_queue.is_some().then(||
                    discoverable_capabilities(capabilities.as_ref().clone(), true));
                if let Some(result) = self.policy.discover_instance(
                    identity,
                    &request,
                    Some(legacy.as_ref().unwrap_or(capabilities.as_ref())),
                    Some(runner.as_path()),
                ) {
                    return Some(result);
                }
            }
            if let catalog::Request::Automation(catalog::Automation::WaitStatus {
                harness,
                native_session_id,
                node_ref,
            }) = &request
            {
                if !matches!(identity.caller(),Caller::Principal(p) if p.id==self.policy.principal)
                {
                    return Some(rmcp::model::CallToolResult::structured_error(
                        serde_json::json!({"code":"unauthorized","effect":"none"}),
                    ));
                }
                if harness != &self.harness
                    || node_ref
                        .as_ref()
                        .is_some_and(|n| n != &self.instance.node.0)
                {
                    return Some(rmcp::model::CallToolResult::structured_error(
                        serde_json::json!({"code":"owner_profile_mismatch","effect":"none"}),
                    ));
                }
                if native_session_id.is_empty() || native_session_id.len() > 4096 {
                    return Some(rmcp::model::CallToolResult::structured_error(
                        serde_json::json!({"code":"invalid_native_session","effect":"none"}),
                    ));
                }
                let base = self.waits.call(identity, request.clone()).await?;
                if base.is_error == Some(true) {
                    return Some(base);
                }
                return match &self.process {
                    Some(process) => {
                        let extra = process.call(identity, request).await?;
                        Some(merge_wait_status(base, extra))
                    }
                    None => Some(base),
                };
            }
            if matches!(
                &request,
                catalog::Request::Session(catalog::Session::Resolve { .. })
            ) {
                return self.waits.call(identity, request).await;
            }
            if let Some(result) = super::super::owner_registration::call(
                identity,
                &request,
                &self.registration_probe,
                &self.policy,
                &self.instance,
                &self.authority,
                &self.grants,
            ) {
                return Some(result);
            }
            if let catalog::Request::Session(catalog::Session::RenameForPanel { .. }) = &request {
                return Some(super::session_rename::call(self, identity, &request));
            }
            if let catalog::Request::Session(catalog::Session::PermissionReplyForPanel { .. }) = &request {
                return Some(super::permission_reply::call(self, identity, &request));
            }
            if let Some(result) = super::super::owner_reads::call(
                identity,
                self.authority.caller_session(),
                &request,
                &self.adapter,
                &self.policy,
                &self.instance,
            )
            .await
            {
                if matches!(&request, catalog::Request::Sessions(catalog::Sessions::List { scope: Some(scope), .. }) if scope == "callback_waits") {
                    // A read-only wait map must not trigger inventory registration.
                    return Some(super::super::owner_launch::process_wait_map(result, identity, self.process.as_deref()));
                }
                if matches!(&request, catalog::Request::Sessions(catalog::Sessions::List { .. })) {
                    self.register_inventory(identity);
                }
                return Some(result);
            }
            if matches!(&request, catalog::Request::Create(_)) {
                return self.create.call(identity, request).await;
            }
            if let catalog::Request::Deliver(operation) = request {
                return deliver_to_owner(
                    identity,
                    operation,
                    &self.policy,
                    self.delivery_mode,
                    &self.waits,
                    self.deliver.as_ref(),
                )
                .await;
            }
            if matches!(
                &request,
                catalog::Request::Automation(catalog::Automation::List { .. })
            ) {
                let mut result = self.automation.call(identity, request.clone()).await?;
                if result.is_error != Some(true) {
                    if let Some(process) = &self.process {
                        let extra = process.call(identity, request.clone()).await?;
                        if extra.is_error == Some(true) {
                            return Some(extra);
                        }
                        if let (Some(base), Some(extra)) =
                            (&mut result.structured_content, extra.structured_content)
                            && let (Some(rows), Some(add)) = (
                                base.get_mut("rules")
                                    .and_then(serde_json::Value::as_array_mut),
                                extra.get("rules").and_then(serde_json::Value::as_array),
                            )
                        {
                            rows.extend(add.iter().cloned());
                            let process_rows: Vec<_> = add
                                .iter()
                                .filter(|row| {
                                    row.get("kind").and_then(serde_json::Value::as_str)
                                        == Some("process_completion")
                                })
                                .cloned()
                                .collect();
                            let process_complete = extra.get("complete")
                                == Some(&serde_json::Value::Bool(true))
                                && process_rows.len() == add.len();
                            base["process_gauges"] = serde_json::json!(
                                herder::application::process_diagnostics::list_gauges(
                                    &process_rows,
                                    process_complete
                                )
                            );
                            base["complete"] = serde_json::json!(
                                base.get("complete") == Some(&serde_json::Value::Bool(true))
                                    && process_complete
                            );
                        }
                    }
                    let extra = self.waits.call(identity, request).await?;
                    if extra.is_error == Some(true) {
                        return Some(extra);
                    }
                    if let (Some(base), Some(extra)) =
                        (&mut result.structured_content, extra.structured_content)
                        && let (Some(rows), Some(add)) = (
                            base.get_mut("rules")
                                .and_then(serde_json::Value::as_array_mut),
                            extra.get("rules").and_then(serde_json::Value::as_array),
                        )
                    {
                        rows.extend(add.iter().cloned());
                    }
                }
                if result.is_error != Some(true)
                    && let Some(value) = result.structured_content.take()
                {
                    return Some(rmcp::model::CallToolResult::structured(value));
                }
                return Some(result);
            }
            if let Some(result) = self.waits.call(identity, request.clone()).await {
                return Some(result);
            }
            if let Some(process) = &self.process
                && let Some(result) = process.call(identity, request.clone()).await
            {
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
            if matches!(&request, catalog::Request::Automation(_)) {
                return self.automation.call(identity, request).await;
            }
            let session = match &request {
                catalog::Request::Session(
                    catalog::Session::Messages { session_ref, .. }
                    | catalog::Session::Attachment { session_ref, .. }
                    | catalog::Session::Archive { session_ref, .. }
                    | catalog::Session::Unarchive { session_ref, .. },
                )
                | catalog::Request::Stop(catalog::Stop::Stop { session_ref, .. })
                | catalog::Request::Deliver(catalog::Deliver::Session { session_ref, .. }) => {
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
                let g = match action {
                    Action::Read => {
                        self.policy
                            .session_read_grant(&principal.id, &self.instance, &session)
                    }
                    _ => self
                        .policy
                        .session_write_grant(&principal.id, &self.instance, &session),
                };
                match g {
                    Ok(Some(v)) => grants.push(v),
                    Ok(None) => {}
                    Err(_) => {
                        return Some(rmcp::model::CallToolResult::structured_error(
                            serde_json::json!({"code":"policy_unavailable","effect":"none"}),
                        ));
                    }
                }
            }
            let authority = || {
                ScopedAuthority::new(
                    self.policy.db.clone(),
                    self.policy.gate.clone(),
                    self.policy.generation.clone(),
                )
            };
            match &request {
                catalog::Request::Session(
                    catalog::Session::Archive {
                        session_ref,
                        request_key,
                    }
                    | catalog::Session::Unarchive {
                        session_ref,
                        request_key,
                    },
                ) => {
                    let archived = matches!(
                        &request,
                        catalog::Request::Session(catalog::Session::Archive { .. })
                    );
                    // The adapter's declared capabilities choose the effect: a
                    // registry write waits for nobody, the adapter follows by itself.
                    let reference = session_ref.clone();
                    let method = if archived {
                        "archiveSession"
                    } else {
                        "unarchiveSession"
                    };
                    let effect: Box<
                        dyn FnOnce(&mut herder::store::Writer, &str) -> Result<serde_json::Value, ()>
                            + 'a,
                    > = match registry_archive::route(&self.adapter.capabilities(), !archived) {
                        Route::Registry => Box::new(move |writer, id| {
                            registry_archive::follow(self.adapter.clone(), method, id);
                            registry_archive::store(
                                writer,
                                &principal.id.0,
                                &[(
                                    reference,
                                    registry_archive::marker(archived, registry_archive::OPERATOR),
                                )],
                            )
                            .map(|_| {
                                serde_json::json!({"ok":true,"sessionId":id,
                                    "reason":registry_archive::OPERATOR})
                            })
                        }),
                        Route::Native => Box::new(move |_, id| {
                            self.adapter
                                .raw_call(method, serde_json::json!({"id":id}))
                                .map_err(|_| ())
                        }),
                        Route::Unsupported => {
                            return Some(rmcp::model::CallToolResult::structured_error(
                                serde_json::json!({"code":if archived {"unsupported_archive"} else {"unsupported_unarchive"},"effect":"none"}),
                            ));
                        }
                    };
                    let result = authority().and_then(|a| {
                        a.set_archived_with(
                            identity,
                            &grants,
                            &SessionRef(session_ref.clone()),
                            &self.instance,
                            request_key,
                            archived,
                            effect,
                        )
                    });
                    Some(match result {
                        Ok(ref value) if value["effect"] == "confirmed" => {
                            rmcp::model::CallToolResult::structured(value.clone())
                        }
                        Ok(value) => rmcp::model::CallToolResult::structured_error(value),
                        Err(_) => rmcp::model::CallToolResult::structured_error(
                            serde_json::json!({"code":"archive_unavailable","effect":"unknown"}),
                        ),
                    })
                }
                catalog::Request::Session(_) => match authority() {
                    Ok(a) => {
                        ScopedReadApplication::new(
                            a,
                            self.instance.clone(),
                            grants,
                            Messages(self.adapter.clone()),
                        )
                        .call(identity, request)
                        .await
                    }
                    Err(_) => None,
                },
                catalog::Request::Stop(_) => match authority() {
                    Ok(a) if self.adapter.supports_browser_interrupt() => {
                        ScopedStopApplication::new_with_browser_interrupt(
                            a,
                            self.instance.clone(),
                            grants,
                            self.adapter.clone(),
                        )
                        .call(identity, request)
                        .await
                    }
                    Ok(a) => {
                        ScopedStopApplication::new(a, self.instance.clone(), grants)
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

/// The legacy queue bridge lives at the owner edge, not in the AHAP runner.
fn discoverable_capabilities(mut caps: serde_json::Value, native_queue: bool) -> serde_json::Value {
    if native_queue {
        let control = caps.as_object_mut().map(|caps| caps.entry("controlCapabilities")
            .or_insert_with(|| serde_json::json!({})));
        if let Some(control) = control.and_then(serde_json::Value::as_object_mut) {
            control.insert("queueProcessing".into(), serde_json::Value::Bool(true));
        }
    }
    caps
}

#[test]
fn discovery_only_adds_legacy_queue_when_the_bridge_is_wired() {
    use serde_json::json;
    let declared = json!({"controlCapabilities":{"steer":true}});
    assert_eq!(discoverable_capabilities(declared.clone(), false), declared);
    assert_eq!(discoverable_capabilities(declared, true),
        json!({"controlCapabilities":{"steer":true,"queueProcessing":true}}));
    assert_eq!(discoverable_capabilities(json!({}), true),
        json!({"controlCapabilities":{"queueProcessing":true}}));
}
