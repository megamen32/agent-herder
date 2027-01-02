//! Owner startup: adapter opening, composition root and serve entry.
use super::super::{
    owner_enroll::profiles::{delivery_modes, profile},
    owner_refresh::{runner::{runner_args, RunnerSpec}, seat::SeatInfo},
    owner_launch::Ids,
    owner_policy::OwnerPolicy,
    scoped_profile::{OpenedOwner, OwnerProfile},
};
use super::*;
use herder::{
    adapters::{
        ahap::{AhapClient, AhapConfig},
        ahap_opencode::{AhapOpenCode, AhapPortPolicy},
    },
    application::scoped_stop::{
        automation::ScopedAutomationApplication,
        automation_driver::{self, AutomationTick},
        mcp_create::ScopedCreateApplication,
        mcp_deliver::ScopedDeliverApplication,
        mcp_task_server::{ScopedCreateResolver, ScopedTaskServer},
        process_automation::ProcessAutomationApplication,
        session_recovery::{RecoveryDiscovery, SessionRecovery},
        task_reconcile::ScopedReceiptReconciler,
        wait_automation::{DependencyRegistry, DependencySource, WaitAutomationApplication},
    },
    auth::identity::{
        Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource, VerifiedPrincipal,
    },
    domain::{
        adapter::SendMode,
        address::{InstanceRef, NodeRef},
    },
    mcp::{
        catalog::{self},
        transport::ApplicationPort,
    },
    workflows::{
        WorkflowApplication,
        runtime_mount::{LegacyJobs, WorkflowPorts, WorkflowStore, ahap::AhapWorkflowReader},
    },
};
use herder::application::adapter_lease::claim::{Claim, advertises, claim_writer};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// Directory beside the protected profile's database that holds the adapter lease journals.
const WRITER_LEASE_DIR: &str = "adapter-lease";

pub async fn serve(opened: OpenedOwner) -> Result<(), Box<dyn std::error::Error>> {
    opened.authority.enable_wal()?;
    let registry = Arc::new(DependencyRegistry::new());
    let fallback = opened.clone();
    let source = herder::workflows::InstanceSource::launched(&opened.owner.instance, &opened.owner.ahap_env, &opened.owner.code_home);
    let binding = match build_standalone(opened, registry.clone()) {
        Ok(binding) => binding,
        Err(error) => {
            let reason = error.to_string();
            herder::qlog!("owner adapter startup unavailable cause={reason}");
            super::super::owner_unavailable::build_with_reason(fallback, registry.clone(), reason)?
        }
    };
    registry.configure(vec![binding.source.clone()])?;
    if binding.adapter_available { herder::workflows::publish_running_source(source); }
    automation_driver::start(vec![binding.driver_owner()])?;
    super::super::owner_multi::serve_bindings(vec![binding]).await
}

pub(crate) fn open_adapter(
    owner: &OwnerProfile,
    instance: &InstanceRef,
    lease_dir: Option<&Path>,
) -> Result<(Arc<AhapOpenCode>, SendMode), Box<dyn std::error::Error>> {
    open_adapter_shared(owner, instance, lease_dir).map(|(adapter, mode, _)| (adapter, mode))
}

/// The adapter, its delivery mode, and the AHAP client behind it (kept for runner swaps).
pub(crate) fn open_adapter_shared(
    owner: &OwnerProfile,
    instance: &InstanceRef,
    lease_dir: Option<&Path>,
) -> Result<(Arc<AhapOpenCode>, SendMode, Arc<AhapClient>), Box<dyn std::error::Error>> {
    open_adapter_shared_for_owner(owner,instance,lease_dir,None)
}

/// Only the verified OpenedOwner composition passes a principal here. The
/// reserved metadata is not accepted from ordinary AHAP profiles.
fn open_adapter_shared_for_owner(
    owner: &OwnerProfile,
    instance: &InstanceRef,
    lease_dir: Option<&Path>,
    question_owner: Option<&VerifiedPrincipal>,
) -> Result<(Arc<AhapOpenCode>, SendMode, Arc<AhapClient>), Box<dyn std::error::Error>> {
    let harness = owner.kind.clone();
    let args = runner_args(&RunnerSpec {
        harness: harness.clone(),
        node: instance.node.0.clone(),
        instance: instance.instance_id.clone(),
        script: owner
            .ahap_script
            .as_ref()
            .map(|script| script.to_string_lossy().into_owned()),
        direct: owner.ahap_args.clone(),
        lease_writer: owner.lease_writer().is_some(),
        has_runner: owner.has_ahap_runner(),
    })?;
    let mut env = vec![
        (
            "HOME".into(),
            owner.code_home.to_string_lossy().into_owned(),
        ),
        ("PATH".into(), "/usr/bin:/bin".into()),
        ("AHAP_HOST_ID".into(), instance.node.0.clone()),
        ("AHAP_INSTANCE_ID".into(), instance.instance_id.clone()),
    ];
    if let Some(endpoint) = owner.ahap_base_url.clone() {
        env.push(("AHAP_OPENCODE_BASE_URL".into(), endpoint));
    }
    env.extend(owner.ahap_env.clone());
    // Only the known built-in Claude CLI worker has the owned detached
    // process path. Do not send this metadata to an arbitrary AHAP script.
    let native_question_worker = harness==herder::adapters::claude::HARNESS && owner.ahap_script.is_none()
        && matches!(owner.ahap_env.get("ENABLE_CLAUDE_SDK").map(String::as_str),Some("0"|"false"|"no"))
        && matches!(owner.ahap_env.get("CLAUDE_WORKER_PERMISSION_MODE").map(String::as_str),Some("dontAsk"|"acceptEdits"))
        && herder::adapters::claude::owner_binding::native_worker(&owner.executable);
    herder::adapters::claude::owner_binding::install_verified_owner_metadata(
        &mut env,question_owner,instance,native_question_worker)?;
    let (lease_env, claim) = writer_lease(owner, instance, lease_dir);
    env.extend(lease_env);
    let writer_lock = match &claim {
        Some(claim) => Some(claim.lock.try_clone()?),
        None => None,
    };
    let local = profile(&harness);
    if local.http_binding
        && !env.iter().any(|(name, _)| name == "AHAP_OPENCODE_PASSWORD")
        && let Some(password) = std::env::var_os("AHAP_OPENCODE_PASSWORD")
    {
        env.push((
            "AHAP_OPENCODE_PASSWORD".into(),
            password
                .into_string()
                .map_err(|_| "invalid password encoding")?,
        ));
    }
    let config = AhapConfig {
        instance_id: instance.instance_id.clone(),
        harness: harness.clone(),
        executable: owner.executable.clone(),
        args,
        cwd: owner.cwd.clone(),
        env,
        // Browser operations compose several existing 30-second transport calls
        // (inventory, pinned-page lookup, account verification). The outer
        // deadline must not kill a healthy inner call after only 20 seconds.
        // Expiry still poisons the runner and never retries a mutation.
        timeout: if local.browser {
            herder::adapters::browser::BROWSER_RPC_TIMEOUT
        } else if local.web_inventory {
            // The SDK waits 30s for the queued user echo. Let it return its
            // receipt timeout while the native turn continues to a terminal reply.
            Duration::from_secs(40)
        } else {
            Duration::from_secs(20)
        },
    };
    // The MCP controller gives Close -> Start ten seconds in total. Reserve
    // three seconds for core/compat startup after bounded owner handshakes.
    let client = if let Some(principal)=question_owner.filter(|_|native_question_worker){
        AhapClient::open_owned_claude_question_runner(config,Duration::from_secs(7),writer_lock,principal,instance)
    }else{
        AhapClient::open_bounded_startup_holding(config,local.browser,Duration::from_secs(7),writer_lock)
    }
        .map_err(|error| -> Box<dyn std::error::Error> {
            Box::new(super::super::owner_unavailable::AdapterStartupUnavailable(
                format!("AHAP {harness} startup failed: {error:?}"),
            ))
        })?;
    if let Some(claim) = &claim {
        open_writes(claim, owner, &client);
    }
    let (delivery_mode, initial_delivery_mode) =
        delivery_modes(local.http_binding, &client.capabilities());
    let client = Arc::new(client);
    let adapter = Arc::new(
        AhapOpenCode::new_with_policy(
            client.clone(),
            instance.clone(),
            owner.cwd.clone(),
            "Herder".into(),
            AhapPortPolicy {
                harness: harness.clone(),
                initial_delivery_mode,
            },
        )
        .map_err(|_| "AHAP capabilities invalid")?,
    );
    Ok((adapter, delivery_mode, client))
}
/// The writer lease for a runner that declares one. The claim happens before the runner
/// starts. A refused claim starts the runner without the lease variables: it serves reads
/// only, and the reason goes to stderr. The owner keeps running either way.
fn writer_lease(
    owner: &OwnerProfile,
    instance: &InstanceRef,
    dir: Option<&Path>,
) -> (Vec<(String, String)>, Option<Claim>) {
    let (Some(writer), Some(dir)) = (owner.lease_writer(), dir) else {
        return (Vec::new(), None);
    };
    match claim_writer(dir, &instance.node.0, writer.journal_instance) {
        Ok(claim) => {
            eprintln!("owner writer lease claimed generation={}", claim.generation);
            let env = vec![
                (writer.host_env.to_owned(), instance.node.0.clone()),
                (writer.state_dir_env.to_owned(), dir.to_string_lossy().into_owned()),
                (writer.generation_env.to_owned(), claim.generation.to_string()),
            ];
            (env, Some(claim))
        }
        Err(reason) => {
            eprintln!(
                "owner writer lease unavailable, serving reads only harness={} instance={} cause={reason}",
                owner.kind, instance.instance_id
            );
            (Vec::new(), None)
        }
    }
}

/// The runner has answered its handshake. The journal opens for sends only when the runner
/// advertises every writer method; otherwise it stays Starting and sends stay closed.
fn open_writes(claim: &Claim, owner: &OwnerProfile, client: &AhapClient) {
    let methods = owner.lease_writer().map_or(&[][..], |writer| writer.methods);
    let advertised = advertises(methods, |method| client.supports(method));
    match claim.ready(advertised) {
        Ok(()) => eprintln!("owner writer lease ready generation={}", claim.generation),
        Err(reason) => eprintln!(
            "owner writer lease not ready, sends stay closed generation={} cause={reason}",
            claim.generation
        ),
    }
}

pub fn build_with_registry(
    opened: OpenedOwner,
    registry: Arc<DependencyRegistry>,
) -> Result<BoundOwner, Box<dyn std::error::Error>> {
    build(opened, registry, false)
}

/// A fixed single-profile server is the only AHAP mount in this cutover.
/// Mixed and hot-added fleets still use their existing schedule ownership.
pub fn build_standalone(
    opened: OpenedOwner,
    registry: Arc<DependencyRegistry>,
) -> Result<BoundOwner, Box<dyn std::error::Error>> {
    build(opened, registry, true)
}

fn build(
    opened: OpenedOwner,
    registry: Arc<DependencyRegistry>,
    standalone: bool,
) -> Result<BoundOwner, Box<dyn std::error::Error>> {
    let instance = InstanceRef {
        node: NodeRef(opened.owner.node.clone()),
        instance_id: opened.owner.instance.clone(),
    };
    let model_source = super::super::owner_policy::models::Source::profile(&opened.owner);
    let canonical_chat_owner = opened.owner.canonical_chat_owner();
    let harness = opened.owner.kind.clone();
    let lease_dir: Option<PathBuf> = opened
        .database
        .parent()
        .map(|parent| parent.join(WRITER_LEASE_DIR));
    let leased = opened.owner.lease_writer().is_some();
    let ahap_runner = opened.owner.has_ahap_runner();
    let question_owner = VerifiedPrincipal{id:PrincipalId(opened.owner.principal.clone())};
    let (adapter, delivery_mode, ahap) = match open_adapter_shared_for_owner(
        &opened.owner,&instance,lease_dir.as_deref(),Some(&question_owner)) {
        Ok(opened_adapter) => opened_adapter,
        Err(error) => {
            let reason = error.to_string();
            herder::qlog!(
                "owner adapter startup unavailable harness={} instance={} cause={reason}",
                harness, instance.instance_id
            );
            return super::super::owner_unavailable::build_with_reason(opened, registry, reason);
        }
    };
    use super::super::owner_policy::models::Source;
    let model_source = match model_source {
        Source::Unavailable if ahap.supports("listModels") => Source::Ahap(adapter.clone()),
        source => source,
    };
    let native_queue =
        super::super::owner_zcode::NativeQueue::from_profile(&opened.owner, &instance);
    let local = profile(&harness);
    let zcode_store = local.task_index.then(|| {
        super::super::owner_zcode::Store::new(opened.owner.code_home.clone(), instance.clone())
    });
    let extension_files = local
        .task_index
        .then(|| herder::adapters::harness_files::FileHarness::zcode(opened.owner.code_home.clone()));
    let registration_probe = RegistrationProbe {
        adapter: adapter.clone(),
        zcode_store: zcode_store.clone(),
        instance: instance.clone(),
        harness: harness.clone(),
    };
    let recovery = opened.owner.browser_recovery;
    if recovery.is_some() && !adapter.guarded_recovery_supported() {
        return Err("browser recovery requires the guarded native send capability".into());
    }
    let handoff = recovery
        .as_ref()
        .and_then(|profile| profile.legacy_handoff.clone());
    let automatic_continuation = adapter.automatic_continuation_supported();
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
        semantic_profile: opened.profile_path.clone(),
        existing_sessions: opened.owner.existing_sessions,
        principal,
        instance: instance.clone(),
        harness: harness.clone(),
        generation: opened.generation,
        db: opened.database,
        gate: opened.gate,
    });
    let authority = Arc::new(
        opened
            .authority
            .with_owner_harness(&harness)
            .with_caller_session(opened.owner.caller_session.clone()),
    );
    let create = ScopedCreateApplication::new(
        authority.clone(),
        instance.instance_id.clone(),
        grants.clone(),
        adapter.clone(),
        Arc::new(Ids),
        Arc::new(Ids),
        adapter.clone(),
        adapter.clone(),
        policy.clone(),
        "9999-12-31T23:59:59Z".into(),
    )
    .map_err(|_| "invalid create policy")?
    .with_named_cwd(opened.owner.restrict_cwd.then(|| opened.owner.cwd.clone()));
    let create = Arc::new(match &local {
        p if p.thread_binding => {
            create.with_codex_owner(policy.principal.0.clone(), opened.owner.restrict_cwd)
        }
        p if p.http_binding => {
            create.with_opencode_owner(policy.principal.0.clone(), opened.owner.restrict_cwd)
        }
        p if p.native_runner && p.model_at_create && adapter.capabilities()["modelAtCreate"] == true =>
            create.with_opencode_owner(policy.principal.0.clone(), opened.owner.restrict_cwd),
        p if p.native_runner => create,
        // The working directory stays the owner's own: a project cannot be named here.
        p if p.model_at_create => create.with_opencode_owner(policy.principal.0.clone(), true),
        _ => create,
    });
    let config = herder::application::process_bindings::ProcessRuntimeConfig::from_environment()?;
    let mut deliver = ScopedDeliverApplication::new(
        authority.clone(),
        instance.clone(),
        grants.clone(),
        adapter.clone(),
        adapter.clone(),
        "9999-12-31T23:59:59Z".into(),
    )
    .map_err(|_| "invalid delivery policy")?
    .with_delivery_mode(delivery_mode)
    .map_err(|_| "unsupported delivery mode")?
    .with_policy(policy.clone())
    .with_automatic_continuation(automatic_continuation);
    if let Some(config) = &config {
        deliver = deliver.with_delivery_keys(Arc::new(
            herder::application::delivery_keys::DeliveryKeyRegistry::new(config.resources.clone())?,
        ));
    }
    let deliver: Arc<dyn ApplicationPort> = Arc::new(deliver);
    let deliver = if profile(&harness).web_inventory {
        Arc::new(super::super::owner_claude::CloudDelivery {
            inner: deliver,
            adapter: adapter.clone(),
            policy: policy.clone(),
        })
    } else {
        deliver
    };
    // Only background deliveries use the adapter's typed automatic seam.
    let mut automatic_deliver = ScopedDeliverApplication::new(
        authority.clone(),
        instance.clone(),
        grants.clone(),
        adapter.clone(),
        Arc::new(adapter.for_automatic_continuation()),
        "9999-12-31T23:59:59Z".into(),
    )
    .map_err(|_| "invalid automatic delivery policy")?
    .with_delivery_mode(delivery_mode)
    .map_err(|_| "unsupported automatic delivery mode")?
    .with_policy(policy.clone())
    .with_automatic_continuation(automatic_continuation);
    if let Some(config) = &config {
        automatic_deliver = automatic_deliver.with_delivery_keys(Arc::new(
            herder::application::delivery_keys::DeliveryKeyRegistry::new(config.resources.clone())?,
        ));
    }
    let automatic_deliver = Arc::new(automatic_deliver);
    let automation = Arc::new(
        ScopedAutomationApplication::new(
            authority.clone(),
            instance.clone(),
            grants.clone(),
            policy.clone(),
            adapter.clone(),
            automatic_deliver.clone(),
            match delivery_mode {
                SendMode::Queue => catalog::DeliveryMode::Queue,
                _ => catalog::DeliveryMode::Start,
            },
        )
        .with_automatic_continuation(automatic_continuation),
    );
    let reconciler = Arc::new(ScopedReceiptReconciler::new(
        authority.clone(),
        adapter.clone(),
    ));
    let resources = match &config {
        Some(config) => Some(Arc::new(
            herder::application::process_resources::ProcessResourceApplication::new(
                config.clone(),
            )?,
        ) as Arc<dyn ApplicationPort>),
        None => None,
    };
    let process = match config {
        Some(config) => {
            let process = Arc::new(
                ProcessAutomationApplication::new(
                    authority.clone(),
                    instance.clone(),
                    grants.clone(),
                    policy.clone(),
                    automatic_deliver.clone(),
                    match delivery_mode {
                        SendMode::Queue => catalog::DeliveryMode::Queue,
                        _ => catalog::DeliveryMode::Start,
                    },
                    reconciler.clone(),
                    config,
                )?
                .with_automatic_continuation(automatic_continuation),
            );
            Some(process)
        }
        None => None,
    };
    let source = Arc::new(DependencySource::new(
        authority.clone(),
        instance.clone(),
        harness.clone(),
        policy.principal.clone(),
        grants.clone(),
        policy.clone(),
        adapter.clone(),
    ).with_local_projects(local.http_binding && herder::adapters::openchamber_project::local(
        opened.owner.ahap_base_url.as_deref(),
    )));
    let workflow_jobs = Arc::new(WorkflowApplication::open_jobs(&policy.db)?);
    let waits = Arc::new(
        WaitAutomationApplication::new(
            source.clone(),
            registry.clone(),
            automatic_deliver.clone(),
            match delivery_mode {
                SendMode::Queue => catalog::DeliveryMode::Queue,
                _ => catalog::DeliveryMode::Start,
            },
            reconciler.clone(),
            policy.clone(),
        )
        .with_workflow_jobs(Some(workflow_jobs.clone()))
        .with_owner_watchdog(adapter.clone())
        .with_automatic_continuation(automatic_continuation)
        .with_recovery_handoff(handoff, adapter.clone()),
    );
    let session_recovery = recovery.map(|profile| {
        Arc::new(SessionRecovery::new(
            authority.clone(),
            adapter.clone(),
            policy.clone(),
            waits.clone(),
            reconciler.clone(),
            profile,
            RecoveryDiscovery::new(adapter.clone(), grants.clone()),
        )) as Arc<dyn AutomationTick>
    });
    let workflows = if let Some(reader) = standalone
        .then(|| AhapWorkflowReader::from_client(ahap.clone()))
        .flatten()
    {
        match WorkflowStore::open_with_jobs(&policy.db, workflow_jobs.clone()) {
            Ok(store) => Some(store.bind(
                identity.clone(),
                &instance,
                &opened.owner.cwd,
                WorkflowPorts {
                    create: create.clone(),
                    create_resolver: Arc::new(ScopedCreateResolver::new(
                        identity.clone(),
                        grants.clone(),
                        authority.clone(),
                        Some(policy.clone()),
                        Some(reconciler.clone()),
                    )),
                    deliver: deliver.clone(),
                    reader: Arc::new(reader),
                },
                LegacyJobs {
                    // Untagged jobs still belong to the legacy binding. All
                    // new runs have this exact AHAP instance in their metadata.
                    resume_untagged: false,
                    include_owner_registry: true,
                },
                None,
            )),
            Err(error) => {
                herder::qlog!("workflow store unavailable instance={} cause={error}", instance.instance_id);
                None
            }
        }
    } else {
        None
    };
    let workflow_engine = workflows.is_some();
    let claude_hooks = (harness == herder::adapters::claude::HARNESS
        && opened.owner.ahap_script.is_none() && opened.owner.ahap_base_url.is_none())
        .then(|| herder::adapters::hook_profiles::inventory::ClaudeProfile::from_settings(
            &opened.owner.code_home, &opened.owner.cwd, &opened.owner.ahap_env,
        ));
    let app = Arc::new(App {
        models: super::super::owner_policy::models::Reader::new(model_source),
        native_queue,
        zcode_store,
        extension_files,
        claude_hooks,
        registration_probe,
        authority: authority.clone(),
        instance: instance.clone(),
        harness: harness.clone(),
        grants: grants.clone(),
        policy: policy.clone(),
        adapter: adapter.clone(),
        delivery_mode,
        create,
        deliver,
        automation,
        waits: waits.clone(),
        process: process.clone(),
        resources,
        inventory: Default::default(),
    });
    let app =
        super::super::owner_coordination::mount(app, Some(workflow_jobs), registry, &instance.node.0, authority.caller_session());
    let app = match workflows {
        Some(runtime) => {
            let (app, activate) = runtime.mount(app);
            activate();
            app
        }
        None => app,
    };
    let server = ScopedTaskServer::new(identity.clone(), grants, authority, app)
        .with_question_adapter((harness==herder::adapters::claude::HARNESS).then_some(herder::application::scoped_stop::mcp_task_server::QuestionAdapter::Claude))
        .with_request_limit(opened.owner.request_limit)
        .with_owner_label(instance.instance_id.clone())
        .with_create_policy(policy.clone())
        .with_reconciler(reconciler);
    Ok(BoundOwner {
        seat: SeatInfo {
            fingerprint: None,
            ahap: Some(ahap),
            leased,
            ahap_runner,
        },
        canonical_chat_owner,
        callback_mode: automatic_continuation.then_some(if delivery_mode == SendMode::Start {
            catalog::DeliveryMode::Start
        } else {
            catalog::DeliveryMode::Queue
        }),
        callback_control: None,
        callback_events: None,
        adapter_available: true,
        workflow_engine,
        legacy_workflow_owner: false,
        autopilot: None,
        session_recovery,
        server,
        policy,
        instance,
        process,
        harness,
        waits,
        source,
        identity,
        caller_session: opened.owner.caller_session.clone(),
        startup_reason: None,
    })
}
