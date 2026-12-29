use super::*;
use herder::adapters::codex::{connection::RpcError, read::CodexReadError};

fn retry_initialize(error: &(dyn std::error::Error + 'static), same_claim: bool) -> bool {
    same_claim && matches!(
        error.downcast_ref::<CodexReadError>(),
        Some(CodexReadError::Rpc(RpcError::Remote { code: Some(-32000), .. }))
    )
}

#[test]
fn initialize_retry_requires_server_rejection_and_current_claim() {
    let rejected = |code| CodexReadError::Rpc(RpcError::Remote {
        request_id: 1, code: Some(code), message: String::new(),
    });
    assert!(retry_initialize(&rejected(-32000), true));
    assert!(!retry_initialize(&rejected(-32000), false));
    assert!(!retry_initialize(&rejected(-32602), true));
    assert!(!retry_initialize(&CodexReadError::Rpc(RpcError::Timeout { request_id: 1 }), true));
    assert!(!retry_initialize(&CodexReadError::ProfileMismatch {
        expected: "home".into(), observed: "other".into(),
    }, true));
}

pub(crate) fn build(
    opened: OpenedOwner,
    runner: RecoveryRunner,
) -> Result<super::super::owner_opencode::BoundOwner, Box<dyn std::error::Error>> {
    let registry = Arc::new(DependencyRegistry::new());
    let binding = build_owner(opened, registry.clone(), runner)?;
    registry.configure(vec![binding.source.clone()])?;
    Ok(binding)
}

pub fn build_with_registry(
    opened: OpenedOwner,
    registry: Arc<DependencyRegistry>,
) -> Result<super::super::owner_opencode::BoundOwner, Box<dyn std::error::Error>> {
    build_owner(opened, registry, RecoveryRunner::Mcp)
}

pub(crate) fn build_owner(
    opened: OpenedOwner,
    registry: Arc<DependencyRegistry>,
    runner: RecoveryRunner,
) -> Result<super::super::owner_opencode::BoundOwner, Box<dyn std::error::Error>> {
    let instance = InstanceRef {
        node: NodeRef(opened.owner.node.clone()),
        instance_id: opened.owner.instance.clone(),
    };
    let process = codex_process(&opened.owner, &instance)?;
    let workspace = process.cwd.clone();
    let quota_config = QuotaConfigReader::new(process.clone());
    let code_home = process.code_home.clone();
    let metadata_inventory_home = opened
        .owner
        .codex_metadata_inventory
        .then(|| process.code_home.clone());
    let timeout = Duration::from_secs(20);
    // Retry only the first read-only handshake, before creating controls or recovery jobs.
    let open = || NativeReader::open(process.clone(), instance.clone(), timeout);
    let reopened = Arc::new(open().or_else(|error| {
        let (Some(expected), Some(recovery)) = (&opened.codex_http_start, &opened.owner.codex_recovery)
        else { return Err(error) };
        let store = herder::application::adapter_lease::Store::new(
            &recovery.autopilot_state_dir, &instance.node.0, &instance.instance_id,
        )?;
        let current = || expected.http_starting() && store.load().is_ok_and(|j| &j == expected);
        if !retry_initialize(error.as_ref(), current()) {
            return Err(error);
        }
        std::thread::sleep(Duration::from_millis(250));
        if !current() { return Err(error); }
        open()
    })?);
    let messages = Arc::new(Mutex::new(CodexReader::open(process.clone(), timeout)?));
    let workflow_messages = Arc::new(Mutex::new(CodexReader::open(
        process.clone(),
        Duration::from_secs(2),
    )?));
    let catalog_process = process.clone();
    let control = Arc::new(Control {
        create: Arc::new(CodexCreateControl::open(
            process,
            instance.clone(),
            timeout,
        )?),
        reader: messages.clone(),
        database: opened.database.clone(),
        metadata_inventory_home: metadata_inventory_home.clone(),
    });
    let reader = Arc::new(OwnerNativeReader {
        control: control.clone(),
        reopened: reopened.clone(),
    });
    let principal = PrincipalId(opened.owner.principal);
    let identity = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: principal.clone(),
        }),
        None,
    );
    let target = serde_json::to_string(&instance)?;
    let grants = vec![Grant {
        principal: principal.clone(),
        resource: PrivateResource::Resource(format!("instance:{target}")),
        action: Action::Write,
    }];
    let policy = Arc::new(OwnerPolicy {
        semantic_profile: opened.profile_path.clone(),
        existing_sessions: Vec::new(),
        principal,
        instance: instance.clone(),
        harness: profiles::THREAD_OWNER.into(),
        generation: opened.generation,
        db: opened.database,
        gate: opened.gate,
    });
    let authority = Arc::new(
        opened
            .authority
            .with_caller_session(opened.owner.caller_session.clone()),
    );
    let config = herder::application::process_bindings::ProcessRuntimeConfig::from_environment()?;
    let native_exec = super::super::owner_exec::open(
        (opened.owner.native_exec.clone(), opened.owner_host_exec.then_some(opened.owner.cwd.as_path())),
        config.as_ref(),
        &policy,
        &authority,
        &identity,
    )?;
    let mut deliver = ScopedDeliverApplication::new(
        authority.clone(),
        instance.clone(),
        grants.clone(),
        reader.clone(),
        control.clone(),
        "9999-12-31T23:59:59Z".into(),
    )
    .map_err(|_| "invalid delivery policy")?
    .with_policy(policy.clone());
    if let Some(config) = &config {
        deliver = deliver.with_delivery_keys(Arc::new(
            herder::application::delivery_keys::DeliveryKeyRegistry::new(config.resources.clone())?,
        ));
    }
    let deliver = Arc::new(deliver);
    let create = Arc::new(
        ScopedCreateApplication::new(
            authority.clone(),
            instance.instance_id.clone(),
            grants.clone(),
            control.clone(),
            Arc::new(Ids),
            Arc::new(Ids),
            reader.clone(),
            control.clone(),
            policy.clone(),
            "9999-12-31T23:59:59Z".into(),
        )
        .map_err(|_| "invalid create policy")?
        .with_codex_owner(policy.principal.0.clone(), opened.owner.restrict_cwd)
        .with_named_cwd(opened.owner.restrict_cwd.then(|| opened.owner.cwd.clone())),
    );
    let reconciler = Arc::new(
        herder::application::scoped_stop::task_reconcile::ScopedReceiptReconciler::new(
            authority.clone(),
            reader.clone(),
        ),
    );
    let source = Arc::new(DependencySource::new(
        authority.clone(),
        instance.clone(),
        profiles::THREAD_OWNER.into(),
        policy.principal.clone(),
        grants.clone(),
        policy.clone(),
        reopened,
    ));
    if metadata_inventory_home.is_some() {
        let a = authority.clone(); let c = control.clone(); let i = identity.clone(); let g = grants.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(60));
            loop {
                tick.tick().await;
                let a = a.clone(); let c = c.clone(); let i = i.clone(); let g = g.clone();
                let _ = tokio::task::spawn_blocking(move || a.register_inventory(&i, &g, c.as_ref(), Default::default())).await;
            }
        });
    }
    let handoff = opened
        .owner
        .codex_recovery
        .as_ref()
        .and_then(|profile| profile.legacy_handoff.clone());
    let workflow_jobs = Arc::new(WorkflowApplication::open_jobs(&policy.db)?);
    let waits = Arc::new(
        WaitAutomationApplication::new(
            source.clone(),
            registry.clone(),
            deliver.clone(),
            catalog::DeliveryMode::Start,
            reconciler.clone(),
            policy.clone(),
        )
        .with_workflow_jobs(Some(workflow_jobs.clone()))
        .with_recovery_handoff(handoff, control.clone()),
    );
    let autopilot = opened
        .owner
        .codex_autopilot
        .map(|profile| {
            SessionAutopilot::new(
                source.clone(),
                control.create.share_native_control(),
                reconciler.clone(),
                policy.clone(),
                &policy.principal.0,
                profile,
            )
            .map(Arc::new)
        })
        .transpose()?;
    let session_recovery = opened
        .owner
        .codex_recovery
        .filter(|profile| profile.runner == runner)
        .map(|profile| {
            Arc::new(SessionRecovery::new(
                authority.clone(),
                control.create.share_native_control(),
                policy.clone(),
                waits.clone(),
                reconciler.clone(),
                profile,
                RecoveryDiscovery::new(control.clone(), grants.clone()),
            )) as Arc<dyn automation_driver::AutomationTick>
        });
    let resources = match &config {
        Some(config) => Some(Arc::new(
            herder::application::process_resources::ProcessResourceApplication::new(
                config.clone(),
            )?,
        ) as Arc<dyn ApplicationPort>),
        None => None,
    };
    let process = config
        .map(|config| {
            ProcessAutomationApplication::new(
                authority.clone(),
                instance.clone(),
                grants.clone(),
                policy.clone(),
                deliver.clone(),
                catalog::DeliveryMode::Start,
                reconciler.clone(),
                config,
            )
            .map(|process| Arc::new(process.with_automatic_continuation(true)))
        })
        .transpose()?;
    // Keep real resource waits disconnected until GPTAdmin #210 is verified.
    let workflows = open_workflow_host(
        (&policy.db, workflow_jobs.clone(), opened.legacy_workflow_owner),
        identity.clone(),
        (create.clone(), deliver.clone()),
        Arc::new(ScopedCreateResolver::new(
            identity.clone(),
            grants.clone(),
            authority.clone(),
            Some(policy.clone()),
            Some(reconciler.clone()),
        )),
        Arc::new(CodexWorkflowReader {
            messages: workflow_messages,
            control: Some(control.clone()),
        }),
        &instance.instance_id,
        &workspace,
        native_exec,
    )?;
    activate_workflows(&workflows);
    let app = Arc::new(OwnerApp {
        models: super::super::owner_policy::models::Reader::new(
            super::super::owner_policy::models::Source::codex(catalog_process, timeout),
        ),
        quota_config,
        workspace,
        code_home,
        metadata_inventory_home,
        authority: authority.clone(),
        instance: instance.clone(),
        grants: grants.clone(),
        policy: policy.clone(),
        messages,
        index_observation: IndexObservationSlot::default(),
        reader,
        create: create.clone(),
        deliver,
        resources,
        interrupt: control.clone(),
        waits: waits.clone(),
        process: process.clone(),
        autopilot: autopilot.clone(),
        workflows: workflows.clone(),
    });
    let app = super::super::owner_coordination::mount(app, Some(workflow_jobs), registry, &instance.node.0, authority.caller_session());
    // After the mount, so that `herder()` in a workflow reaches mail and goals too.
    let _ = workflows.attach_reads(app.clone());
    let server = ScopedTaskServer::new(identity.clone(), grants, authority, app)
        .with_question_adapter(Some(herder::application::scoped_stop::mcp_task_server::QuestionAdapter::Codex))
        .with_request_limit(opened.owner.request_limit)
        .with_owner_label(instance.instance_id.clone())
        .with_create_queue(create)
        .with_saturated_stop_hold()
        .with_create_policy(policy.clone())
        .with_reconciler(reconciler);
    Ok(super::super::owner_opencode::BoundOwner {
        seat: Default::default(),
        canonical_chat_owner: false,
        callback_mode: Some(catalog::DeliveryMode::Start),
        callback_control: Some(super::super::owner_opencode::CallbackCodex {
            control: control.create.share_native_control(),
            reader: control.reader.clone(),
        }),
        callback_events: None,
        adapter_available: true,
        workflow_engine: true,
        legacy_workflow_owner: opened.legacy_workflow_owner,
        autopilot,
        process,
        harness: profiles::THREAD_OWNER.into(),
        session_recovery,
        waits,
        source,
        identity: identity.clone(),
        server,
        policy,
        instance,
        caller_session: opened.owner.caller_session.clone(),
        startup_reason: None,
    })
}

pub(crate) fn codex_process(
    owner: &super::super::scoped_profile::OwnerProfile,
    instance: &InstanceRef,
) -> Result<CodexInstance, Box<dyn std::error::Error>> {
    let binding = owner
        .ahap_env
        .get("AHAP_CODEX_BIN")
        .zip(owner.ahap_env.get("CODEX_HOME"))
        .zip(owner.ahap_env.get("AHAP_CODEX_CWD"));
    let (executable, code_home, cwd) = match binding {
        Some(((executable, code_home), cwd)) if profiles::profile(&owner.kind).thread_binding => {
            (executable.into(), code_home.into(), cwd.into())
        }
        _ => (
            owner.executable.clone(),
            owner.code_home.clone(),
            owner.cwd.clone(),
        ),
    };
    Ok(CodexInstance {
        instance_id: instance.instance_id.clone(),
        executable,
        code_home,
        cwd,
        socket_path: owner.ahap_env.get("AHAP_CODEX_SOCKET").map(Into::into),
    })
}

pub(crate) fn has_native_opencode_binding(owner: &super::super::scoped_profile::OwnerProfile) -> bool {
    profiles::profile(&owner.kind).http_binding && owner.ahap_script.is_none() && owner.ahap_base_url.is_some()
}
