//! Preserve a configured owner's authority when only its adapter transport is offline.
//! Native workflows require their own explicit protected-profile capability.
use super::{
    owner_opencode::BoundOwner,
    owner_policy::OwnerPolicy,
    scoped_profile::{AdapterStartup, OpenedOwner},
};
use herder::{
    application::scoped_stop::{
        create_prompt::FreshSessionGrantPolicy,
        mcp_task_server::ScopedTaskServer,
        task_reconcile::TaskReconciler,
        wait_automation::{
            DependencyRegistry, DependencySource, NativeTurn, NativeTurnReader,
            WaitAutomationApplication,
        },
    },
    auth::identity::{
        Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource, VerifiedPrincipal,
    },
    domain::{
        adapter::ReadError,
        address::{InstanceRef, NodeRef, SessionAddress},
    },
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
};
use rmcp::model::CallToolResult;
use serde_json::json;
use std::sync::Arc;

#[derive(Debug)]
pub(super) struct AdapterStartupUnavailable(pub(super) String);
impl std::fmt::Display for AdapterStartupUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "owner adapter startup unavailable: {}", self.0)
    }
}
impl std::error::Error for AdapterStartupUnavailable {}

struct UnavailableReader;
impl NativeTurnReader for UnavailableReader {
    fn current_turn(&self, _: &SessionAddress) -> Result<Option<NativeTurn>, ReadError> {
        Err(ReadError("owner adapter unavailable".into()))
    }
}
impl herder::workflows::WorkflowCompletionReader for UnavailableReader {
    fn completion(
        &self,
        _: &str,
        _: Option<&str>,
    ) -> Result<Option<herder::workflows::WorkflowCompletion>, String> {
        Err("owner adapter unavailable".into())
    }
}
struct NoReconciliation;
impl TaskReconciler for NoReconciliation {
    fn reconcile(
        &self,
        _: ConnectionIdentity,
        _: Vec<Grant>,
        _: String,
        _: Option<Arc<dyn FreshSessionGrantPolicy + Send + Sync>>,
    ) {
    }
}
struct RefuseNative {
    principal: PrincipalId,
    reason: String,
}
impl ApplicationPort for RefuseNative {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let authorized =
                matches!(identity.caller(), Caller::Principal(p) if p.id == self.principal);
            // An offline adapter still answers the projects read with its cause
            // and the call that helps, never with a bare refusal (2026-12-27 wish).
            if authorized
                && matches!(request, catalog::Request::Discover(catalog::Discover::Projects { .. }))
            {
                return Some(CallToolResult::structured(
                    herder::application::fleet::meshd::fanout::projects_unavailable(&format!(
                        "No project is shown because this instance's adapter is unavailable: {}.",
                        self.reason
                    )),
                ));
            }
            Some(CallToolResult::structured_error(json!({
                "code":if authorized {"owner_adapter_unavailable"} else {"unauthorized"},
                "reason":if authorized {self.reason.clone()} else {"unauthorized".into()},
                "effect":"none"
            })))
        })
    }
}
struct App {
    workflows: Arc<herder::workflows::WorkflowApplication>,
    adapter_startup: Option<AdapterStartup>,
    messages: Option<std::sync::Mutex<super::owner_extra_harnesses::BoundMessages>>,
    models: super::owner_policy::models::Reader,
    policy: Arc<OwnerPolicy>,
    waits: Arc<WaitAutomationApplication>,
    refuse: Arc<RefuseNative>,
    reason: String,
}
pub(super) fn message_page_complete(harness: &str, page: &serde_json::Value) -> bool {
    match page.get("complete").and_then(serde_json::Value::as_bool) {
        Some(complete) => complete,
        None => {
            use super::owner_enroll::profiles::{Reader, profile};
            profile(harness).reader == Reader::Archive && page["partial"] == false
        }
    }
}

fn export_failure_reason<'a>(code: &str, startup_reason: &'a str) -> Option<&'a str> {
    (code == "owner_adapter_unavailable").then_some(startup_reason)
}

/// Missing providers are a normal installation state. A configured provider
/// that failed remains diagnosable, while the capability-free owner is not an
/// error at all.
fn availability(
    adapter_startup: Option<AdapterStartup>,
    reason: &str,
) -> (&'static str, Option<&str>) {
    match adapter_startup {
        Some(AdapterStartup::NotInstalled) => ("not_installed", None),
        Some(AdapterStartup::NeedsConfiguration) => ("unavailable", Some("adapter_configuration_required")),
        Some(AdapterStartup::Ready | AdapterStartup::ExecutableMissing | AdapterStartup::ExecutableRefused) | None => ("unavailable", Some(reason)),
    }
}
impl ApplicationPort for App {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let request = request.into_owner_read();
            if let Some(result) = super::owner_reads::indexed_call(
                identity,
                &request,
                &self.policy,
                &self.policy.instance,
            ) {
                return Some(result);
            }
            if matches!(
                &request,
                catalog::Request::Workflow(_) | catalog::Request::Block(_)
            )
            {
                return self.workflows.call(identity, request).await;
            }
            if matches!(
                &request,
                catalog::Request::JobGet(_)
                    | catalog::Request::JobCancel(_)
                    | catalog::Request::JobList(_)
            )
            {
                return self.workflows.call_jobs(identity, request).await;
            }
            if let Some(result) = self.models.call(identity, &request, &self.policy).await {
                return Some(result);
            }
            if let (
                Some(reader),
                catalog::Request::Session(catalog::Session::Messages {
                    session_ref,
                    cursor,
                    ..
                }),
            ) = (&self.messages, &request)
            {
                use herder::application::scoped_stop::mcp_read::ScopedMessageReader;
                let result = match super::owner_reads::authorize_reference(
                    identity,
                    &self.policy,
                    &self.policy.instance,
                    session_ref,
                ) {
                    Err(code) => Err(code),
                    Ok(_) if cursor.is_some() => Err("unsupported_cursor"),
                    Ok((reference, address, _)) => {
                        let revision = super::owner_reads::observation_revision(
                            identity,
                            &self.policy,
                            &reference,
                        )
                        .ok();
                        reader.lock().map_err(|_| ())
                            .and_then(|mut reader| reader.read_messages(&address))
                            .map(|page| {
                                let rows = page["messages"].as_array().map(|rows| herder::search::observation::message_observations(rows)).unwrap_or_default();
                                if let Some(expected) = &revision {
                                    super::owner_reads::observe_messages_at(identity, &self.policy, &reference, &rows, message_page_complete(&self.policy.harness, &page), expected);
                                }
                                // The private evidence leaves the public page: name the replies the index holds final first.
                                let mut page = page;
                                page["ended_message_ids"] = json!(herder::search::observation::final_message_ids(&rows));
                                json!({"session_ref":reference.0,"page":herder::search::observation::public_page(page)})
                            })
                            .map_err(|_| "source_unavailable")
                    }
                };
                return Some(match result {
                    Ok(data) => CallToolResult::structured(data),
                    Err(code) => {
                        CallToolResult::structured_error(json!({"code":code,"effect":"none"}))
                    }
                });
            }
            if let Some(mut result) = self.policy.discover_instance(identity, &request, None, None) {
                if self.messages.is_none()
                    && result.is_error != Some(true)
                    && let Some(mut data) = result.structured_content.take()
                {
                    let (status, status_reason) =
                        availability(self.adapter_startup, &self.reason);
                    for field in ["instances"] {
                        if let Some(rows) = data[field].as_array_mut() {
                            for row in rows {
                                row["availability"] = json!(status);
                                if let Some(reason) = status_reason {
                                    row["reason"] = json!(reason);
                                }
                            }
                        }
                    }
                    return Some(CallToolResult::structured(data));
                }
                return Some(result);
            }
            if let catalog::Request::Export(catalog::Export::Export { session_ref, .. }) = &request
            {
                let code = match super::owner_reads::authorize_reference(
                    identity,
                    &self.policy,
                    &self.policy.instance,
                    session_ref,
                ) {
                    Ok(_) => "owner_adapter_unavailable",
                    Err(code) => code,
                };
                let mut value =
                    json!({"code":code,"host":self.policy.instance.node.0,"effect":"none"});
                if let Some(reason) = export_failure_reason(code, &self.reason) {
                    value["reason"] = json!(reason);
                }
                return Some(CallToolResult::structured_error(value));
            }
            if matches!(
                &request,
                catalog::Request::Session(catalog::Session::Resolve { .. })
            ) {
                // Canonical owner resolution still includes this profile's pinned
                // authority; being offline never removes it from ambiguity checks.
                return self.waits.call(identity, request).await;
            }
            self.refuse.call(identity, request).await
        })
    }
}

pub(super) fn build(
    opened: OpenedOwner,
    registry: Arc<DependencyRegistry>,
) -> Result<BoundOwner, Box<dyn std::error::Error>> {
    let reason = match opened.adapter_startup {
        Some(AdapterStartup::ExecutableMissing) => "adapter_executable_missing",
        Some(AdapterStartup::ExecutableRefused) => "adapter_executable_untrusted",
        _ => "adapter_startup_unavailable",
    };
    build_with_reason(opened, registry, reason.into())
}

pub(super) fn build_with_reason(
    opened: OpenedOwner,
    registry: Arc<DependencyRegistry>,
    reason: String,
) -> Result<BoundOwner, Box<dyn std::error::Error>> {
    // Offline transport must not suppress validation of static runtime policy.
    let runtime = herder::application::process_bindings::ProcessRuntimeConfig::from_environment()?;
    let model_source = super::owner_policy::models::Source::profile(&opened.owner);
    let instance = InstanceRef {
        node: NodeRef(opened.owner.node.clone()),
        instance_id: opened.owner.instance.clone(),
    };
    let mounted = if opened.adapter_offline_at_launch() {
        None
    } else {
        super::owner_extra_harnesses::Mounted::from_owner(&opened.owner, instance.clone())
    };
    let (models, messages) = match mounted {
        Some(m) => (
            m.models,
            m.messages.ok().flatten().map(std::sync::Mutex::new),
        ),
        None => (super::owner_policy::models::Reader::new(model_source), None),
    };
    let adapter_available = messages.is_some();
    let harness = opened.owner.kind;
    let principal = PrincipalId(opened.owner.principal);
    let identity = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: principal.clone(),
        }),
        None,
    );
    let grants = vec![Grant {
        principal: principal.clone(),
        resource: PrivateResource::Resource(format!(
            "instance:{}",
            serde_json::to_string(&instance)?
        )),
        action: Action::Write,
    }];
    let policy = Arc::new(OwnerPolicy {
        callback_cache: Default::default(),
        semantic_profile: opened.profile_path.clone(),
        existing_sessions: opened.owner.existing_sessions,
        principal: principal.clone(),
        instance: instance.clone(),
        harness: harness.clone(),
        generation: opened.generation,
        db: opened.database,
        gate: opened.gate,
    });
    let authority = Arc::new(
        opened
            .authority
            .with_caller_session(opened.owner.caller_session.clone()),
    );
    let native_exec = super::owner_exec::open_or_degrade(
        (
            opened.owner.native_exec.clone(),
            opened.owner_host_exec.then_some(opened.owner.cwd.as_path()),
        ),
        runtime.as_ref(),
        &policy,
        &authority,
        &identity,
    );
    let refuse = Arc::new(RefuseNative {
        principal: principal.clone(),
        reason: reason.clone(),
    });
    let workflow_jobs = Arc::new(herder::workflows::WorkflowApplication::open_jobs(&policy.db)?);
    let mut application = herder::workflows::WorkflowApplication::open_with_jobs(
        &policy.db, workflow_jobs.clone(),
    )?.with_legacy_jobs(opened.local_cabinet && opened.legacy_workflow_owner);
    // A personal cabinet is its own scheduler. A fleet adapter going offline
    // must not take over scheduled work from another owner using the same store.
    if opened.local_cabinet {
        application = application.with_host(herder::workflows::WorkflowHost {
            identity: identity.clone(),
            create: refuse.clone(),
            create_resolver: None,
            deliver: refuse.clone(),
            mcp: herder::application::fleet::relay::Relay::link(),
            callback: None,
            reader: Arc::new(UnavailableReader),
            instance_ref: instance.instance_id.clone(),
            cwd: opened.owner.cwd.to_string_lossy().into_owned(),
            reads: Default::default(),
        });
    }
    let workflows = Arc::new(match native_exec {
        Some(native) => application.with_native_exec(native),
        None => application,
    });
    let source = Arc::new(DependencySource::new(
        authority.clone(),
        instance.clone(),
        harness.clone(),
        principal.clone(),
        grants.clone(),
        policy.clone(),
        Arc::new(UnavailableReader),
    ));
    let waits = Arc::new(
        WaitAutomationApplication::new(
            source.clone(),
            registry.clone(),
            refuse.clone(),
            catalog::DeliveryMode::Queue,
            Arc::new(NoReconciliation),
            policy.clone(),
        )
        .with_automatic_continuation(false),
    );
    let app = Arc::new(App {
        workflows: workflows.clone(),
        adapter_startup: opened.adapter_startup,
        models,
        messages,
        policy: policy.clone(),
        waits: waits.clone(),
        refuse,
        reason: reason.clone(),
    });
    let app = super::owner_coordination::mount(
        app, Some(workflow_jobs), registry, &instance.node.0, authority.caller_session(),
    );
    workflows.attach_reads(app.clone());
    workflows.start_tick();
    let server = ScopedTaskServer::new(identity.clone(), grants, authority, app)
        .with_request_limit(opened.owner.request_limit)
        .with_owner_label(instance.instance_id.clone())
        .with_create_policy(policy.clone());
    Ok(BoundOwner {
        seat: Default::default(),
        canonical_chat_owner: false,
        workflow_engine: true,
        legacy_workflow_owner: opened.local_cabinet && opened.legacy_workflow_owner,
        callback_mode: None,
        callback_control: None,
        callback_events: None,
        adapter_available,
        autopilot: None,
        harness,
        session_recovery: None,
        process: None,
        waits,
        source,
        identity,
        server,
        policy,
        instance,
        caller_session: opened.owner.caller_session.clone(),
        startup_reason: Some(reason.clone()),
    })
}

#[cfg(test)]
mod export_diagnostic_tests {
    use super::{export_failure_reason, message_page_complete, RefuseNative};
    use herder::auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal};
    use herder::mcp::{catalog, transport::ApplicationPort};
    use serde_json::json;

    #[test]
    fn native_message_completeness_requires_explicit_source_evidence() {
        for (harness, page, expected) in [
            ("qoder", json!({"partial":false}), true),
            ("qoder", json!({"partial":true}), false),
            ("qoder", json!({}), false),
            ("external", json!({}), false),
            ("external", json!({"partial":false}), false),
            ("external", json!({"complete":true}), true),
            ("qoder", json!({"complete":false,"partial":false}), false),
            ("qoder", json!({"complete":true}), true),
        ] {
            assert_eq!(message_page_complete(harness, &page), expected, "{harness}: {page}");
        }
    }

    #[test]
    fn auth_failure_hides_startup_diagnostic() {
        assert_eq!(export_failure_reason("unauthorized", "secret"), None);
        assert_eq!(
            export_failure_reason("owner_adapter_unavailable", "startup"),
            Some("startup")
        );
    }

    #[tokio::test]
    async fn projects_read_names_the_cause_when_the_adapter_is_offline() {
        let refuse = RefuseNative {
            principal: PrincipalId("owner".into()),
            reason: "startup failed".into(),
        };
        let principal = ConnectionIdentity::new(
            Caller::Principal(VerifiedPrincipal { id: PrincipalId("owner".into()) }),
            None,
        );
        let request = catalog::Request::Discover(catalog::Discover::Projects { instance_ref: None });
        let answer = refuse.call(&principal, request).await.unwrap();
        assert_eq!(answer.is_error, Some(false));
        let payload = answer.structured_content.unwrap();
        assert_eq!(payload["projects"], json!([]));
        assert_eq!(payload["complete"], json!(false));
        assert_eq!(payload["reason"], json!("No project is shown because this instance's adapter is unavailable: startup failed."));
        assert_eq!(payload["help"], json!(herder::application::fleet::meshd::fanout::PROJECTS_HELP));
        let stranger = ConnectionIdentity::new(
            Caller::Principal(VerifiedPrincipal { id: PrincipalId("other".into()) }),
            None,
        );
        let request = catalog::Request::Discover(catalog::Discover::Projects { instance_ref: None });
        let answer = refuse.call(&stranger, request).await.unwrap();
        assert_eq!(answer.is_error, Some(true));
    }

    #[test]
    fn missing_unconfigured_and_failed_adapters_have_distinct_diagnostics() {
        use super::{AdapterStartup, availability};
        assert_eq!(
            availability(Some(AdapterStartup::NotInstalled), "ignored"),
            ("not_installed", None),
        );
        assert_eq!(
            availability(Some(AdapterStartup::NeedsConfiguration), "ignored"),
            ("unavailable", Some("adapter_configuration_required")),
        );
        assert_eq!(
            availability(Some(AdapterStartup::Ready), "handshake failed"),
            ("unavailable", Some("handshake failed")),
        );
    }
}
