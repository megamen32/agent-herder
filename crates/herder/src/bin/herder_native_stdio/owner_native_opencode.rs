//! Trusted Rust owner composition for one native OpenCode HTTP instance.
//!
#[path = "owner_native_opencode/archive.rs"]
mod archive;

#[path = "owner_native_opencode/inbox.rs"]
mod inbox;

#[path = "owner_native_opencode/inventory.rs"]
mod inventory;

use super::{
    owner_launch::open_workflow_host, owner_opencode::BoundOwner, owner_policy::OwnerPolicy,
    scoped_profile::OpenedOwner,
};
use herder::{
    adapters::opencode::{
        connection::{OpenCodeAuth, OpenCodeConnection},
        control::{OpenCodeSessionControl, WAIT_WAKE_PREFIX},
        create::OpenCodeCreateControl,
        read::{OpenCodeMessage, OpenCodeSessionMessages, OpenCodeSessionReader},
    },
    application::{
        delivery_keys::DeliveryKeyRegistry,
        process_bindings::ProcessRuntimeConfig,
        scoped_stop::{
            BoundedFreshRootCreate, BoundedNativeHandoff, BoundedNativeInterrupt, InterruptAttempt,
            ScopedAuthority,
            automation_driver::{self, AutomationTick},
            create_prompt::FreshSessionGrantPolicy,
            mcp_create::ScopedCreateApplication,
            mcp_deliver::ScopedDeliverApplication,
            mcp_read::{ScopedMessageReader, ScopedReadApplication},
            mcp_stop::ScopedStopApplication,
            mcp_task_server::{ScopedCreateResolver, ScopedTaskServer},
            registration::BoundedSessionProbe,
            session_recovery::{RecoveryDiscovery, SessionRecovery},
            task_reconcile::ScopedReceiptReconciler,
            wait_automation::{DependencyRegistry, DependencySource, WaitAutomationApplication},
        },
        target::{NativeCreateControl, NativeCreateOutcome},
    },
    auth::identity::{
        Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource, VerifiedPrincipal,
    },
    config::Profile,
    domain::{
        adapter::{
            Admission, NativeReceipt, NativeSessionControl, NativeSessionReader, Observation,
            ReadError, RequestKey, SendMode, SessionActivity, SessionSnapshot, SubmitError,
        },
        address::{
            Authorization, Availability, Capability, CapabilityVersion, InstanceRef, NodeRef,
            SessionAddress, SessionRef, Support,
        },
        recovery::{
            RecoveryBoundary, RecoveryControl, RecoveryCredential, RecoveryPermit, RecoveryRoute,
        },
    },
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
    workflows::{
        take_unseen_completion, workflow_read_error, AskObservation, WorkflowApplication,
        WorkflowCompletion, WorkflowCompletionReader,
    },
};
#[cfg(test)]
use herder::adapters::opencode::read::opencode_observation;
use serde_json::json;
use std::{
    future::Future,
    sync::{Arc, Mutex},
};

#[path = "owner_native_opencode/native_control.rs"]
mod native_control;

#[path = "owner_native_opencode/native_reader.rs"]
mod native_reader;

#[path = "owner_native_opencode/message_reader.rs"]
mod message_reader;

#[path = "owner_native_opencode/owner_app.rs"]
mod owner_app;

#[path = "owner_native_opencode/observation.rs"]
mod observation;

#[path = "owner_native_opencode/recent_turns.rs"]
mod recent_turns;

#[path = "owner_native_opencode/port.rs"]
mod port;

#[cfg(test)]
#[path = "owner_native_opencode/workflow_reader_tests.rs"]
mod workflow_reader_tests;

use self::{message_reader::*, native_control::*, native_reader::*, observation::*, owner_app::*};

pub async fn build(
    opened: OpenedOwner,
    registry: Arc<DependencyRegistry>,
) -> Result<BoundOwner, Box<dyn std::error::Error>> {
    let (binding, activate) = prepare(opened, registry).await?;
    activate();
    Ok(binding)
}

/// The kind of a failed native start, when the failure came from the OpenCode connection.
pub(super) fn start_failure(
    error: &(dyn std::error::Error + 'static),
) -> Option<herder::adapters::opencode::start_retry::StartFailure> {
    error
        .downcast_ref::<herder::adapters::opencode::connection::OpenCodeConnectionError>()
        .map(herder::adapters::opencode::start_retry::classify)
}

/// `build`, tried again for a short bounded time while the server cannot be reached. Herder's
/// start waits at most `STARTUP_BUDGET` for this owner; after that it comes up unavailable and
/// the background retry takes over.
pub async fn build_with_startup_retry(
    opened: OpenedOwner,
    registry: Arc<DependencyRegistry>,
) -> Result<BoundOwner, Box<dyn std::error::Error>> {
    use herder::adapters::opencode::start_retry::startup_pause;
    let started = std::time::Instant::now();
    let mut failures = 0u32;
    loop {
        let remaining =
            herder::adapters::opencode::start_retry::remaining_budget(started.elapsed());
        if remaining.is_zero() {
            return Err(Box::new(
                herder::adapters::opencode::connection::OpenCodeConnectionError::Transport,
            ));
        }
        let error = match tokio::time::timeout(remaining, build(opened.clone(), registry.clone())).await {
            Ok(Ok(binding)) => return Ok(binding),
            Ok(Err(error)) => error,
            Err(_) => Box::new(
                herder::adapters::opencode::connection::OpenCodeConnectionError::Transport,
            ),
        };
        failures = failures.saturating_add(1);
        let pause = start_failure(error.as_ref())
            .and_then(|failure| startup_pause(failure, failures, started.elapsed()));
        match pause {
            Some(pause) => tokio::time::sleep(pause).await,
            None => return Err(error),
        }
    }
}

pub(super) async fn prepare(
    opened: OpenedOwner,
    registry: Arc<DependencyRegistry>,
) -> Result<(BoundOwner, impl FnOnce() + Send), Box<dyn std::error::Error>> {
    let instance = InstanceRef {
        node: NodeRef(opened.owner.node.clone()),
        instance_id: opened.owner.instance.clone(),
    };
    let profile = Profile {
        runtime_cwd: opened.owner.cwd.clone(),
        worktree_root: opened.owner.cwd.clone(),
        endpoint: opened.owner.ahap_base_url.clone(),
        secret_ref: None,
    };
    let password = opened.owner.ahap_env.get("AHAP_OPENCODE_PASSWORD").cloned();
    let username = opened
        .owner
        .ahap_env
        .get("OPENCODE_SERVER_USERNAME")
        .cloned()
        .unwrap_or_else(|| "opencode".into());
    let auth = password.map(|password| OpenCodeAuth::new(username, password));
    let connection = OpenCodeConnection::open(instance.clone(), &profile, auth).await?;
    let automatic_continuation = connection.api().has_synthetic_queue;
    let control = Arc::new(NativeControl {
        automation: false,
        create: OpenCodeCreateControl::new(connection.clone())
            .with_profile_directory(profile.runtime_cwd.clone()),
        control: OpenCodeSessionControl::new(connection.clone()),
    });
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
        existing_sessions: Vec::new(),
        principal,
        instance: instance.clone(),
        harness: "opencode".into(),
        generation: opened.generation,
        db: opened.database,
        gate: opened.gate,
    });
    let reader = Arc::new(NativeReader {
        reader: OpenCodeSessionReader::new(connection),
        recovery: control.control.clone(),
        index_owner: Some((identity.clone(), policy.clone())),
    });
    let authority = Arc::new(
        opened
            .authority
            .with_caller_session(opened.owner.caller_session.clone()),
    );
    let config = ProcessRuntimeConfig::from_environment()?;
    let native_exec = super::owner_exec::open(
        (
            opened.owner.native_exec.clone(),
            opened.owner_host_exec.then_some(opened.owner.cwd.as_path()),
        ),
        config.as_ref(),
        &policy,
        &authority,
        &identity,
    )?;
    let keys = config
        .map(|c| DeliveryKeyRegistry::new(c.resources))
        .transpose()?
        .map(Arc::new);
    let delivery = |port| -> Result<_, &'static str> {
        let app = ScopedDeliverApplication::new(
            authority.clone(),
            instance.clone(),
            grants.clone(),
            reader.clone(),
            port,
            "9999-12-31T23:59:59Z".into(),
        )
        .map_err(|_| "invalid OpenCode delivery policy")?
        .with_delivery_mode(SendMode::Queue)
        .map_err(|_| "invalid OpenCode delivery mode")?
        .with_policy(policy.clone())
        .with_automatic_continuation(automatic_continuation && keys.is_some());
        Ok(Arc::new(match &keys {
            Some(k) => app.with_delivery_keys(k.clone()),
            None => app,
        }))
    };
    let deliver = delivery(control.clone())?;
    let automatic = delivery(Arc::new(NativeControl {
        automation: true,
        ..(*control).clone()
    }))?;
    let create = Arc::new(
        ScopedCreateApplication::new(
            authority.clone(),
            instance.instance_id.clone(),
            grants.clone(),
            control.clone(),
            Arc::new(super::owner_launch::Ids),
            Arc::new(super::owner_launch::Ids),
            reader.clone(),
            control.clone(),
            policy.clone(),
            "9999-12-31T23:59:59Z".into(),
        )
        .map_err(|_| "invalid OpenCode create policy")?
        .with_named_cwd(opened.owner.restrict_cwd.then(|| opened.owner.cwd.clone()))
        .with_opencode_owner(policy.principal.0.clone(), opened.owner.restrict_cwd),
    );
    let reconciler = Arc::new(ScopedReceiptReconciler::new(
        authority.clone(),
        reader.clone(),
    ));
    let source = Arc::new(DependencySource::new(
        authority.clone(),
        instance.clone(),
        "opencode".into(),
        policy.principal.clone(),
        grants.clone(),
        policy.clone(),
        reader.clone(),
    ).with_local_projects(herder::adapters::openchamber_project::local(opened.owner.ahap_base_url.as_deref())));
    let profile = opened.owner.opencode_recovery;
    let handoff = profile.as_ref().and_then(|p| p.legacy_handoff.clone());
    let workflow_jobs = Arc::new(WorkflowApplication::open_jobs(&policy.db)?);
    let waits = Arc::new(
        WaitAutomationApplication::new(
            source.clone(),
            registry.clone(),
            automatic,
            catalog::DeliveryMode::Queue,
            reconciler.clone(),
            policy.clone(),
        )
        .with_workflow_jobs(Some(workflow_jobs.clone()))
        .with_owner_watchdog(Arc::new(control.control.clone()))
        .with_automatic_continuation(automatic_continuation)
        .with_recovery_handoff(handoff, control.clone()),
    );
    let session_recovery = profile.map(|profile| {
        Arc::new(SessionRecovery::new(
            authority.clone(),
            control.clone(),
            policy.clone(),
            waits.clone(),
            reconciler.clone(),
            profile,
            RecoveryDiscovery::new(control.clone(), grants.clone()),
        )) as Arc<dyn AutomationTick>
    });
    let messages = Arc::new(Mutex::new((*reader).clone()));
    let workflows = open_workflow_host(
        (&policy.db, workflow_jobs.clone(), false),
        identity.clone(),
        (create.clone(), deliver.clone()),
        Arc::new(ScopedCreateResolver::new(
            identity.clone(),
            grants.clone(),
            authority.clone(),
            Some(policy.clone()),
            Some(reconciler.clone()),
        )),
        reader.clone(),
        &instance.instance_id,
        &opened.owner.cwd,
        native_exec,
    )?;
    let app = Arc::new(OwnerApp {
        models: super::owner_policy::models::Reader::new(
            super::owner_policy::models::Source::OpenCode(control.control.connection().clone()),
        ),
        workspace: opened.owner.cwd.clone(),
        authority: authority.clone(),
        instance: instance.clone(),
        grants: grants.clone(),
        policy: policy.clone(),
        reader,
        messages,
        create,
        deliver,
        interrupt: control.clone(),
        waits: waits.clone(),
        workflows: workflows.clone(),
    });
    let app = super::owner_coordination::mount(app, Some(workflow_jobs), registry, &instance.node.0, authority.caller_session());
    // After the mount, so that `herder()` in a workflow reaches mail and goals too.
    let reads = app.clone();
    let activate = move || {
        let _ = workflows.attach_reads(reads);
        super::owner_launch::activate_workflows(&workflows);
    };
    let server = ScopedTaskServer::new(identity.clone(), grants, authority, app)
        .with_forms(OpenCodeSessionReader::new(control.control.connection().clone()))
        .with_request_limit(opened.owner.request_limit)
        .with_owner_label(instance.instance_id.clone())
        .with_saturated_stop_hold()
        .with_create_policy(policy.clone())
        .with_reconciler(reconciler);
    Ok((BoundOwner {
        seat: Default::default(),
        canonical_chat_owner: false,
        callback_mode: Some(catalog::DeliveryMode::Queue),
        callback_control: None,
        callback_events: Some(control.control.connection().clone()),
        adapter_available: true,
        workflow_engine: true,
        legacy_workflow_owner: false,
        autopilot: None,
        harness: "opencode".into(),
        session_recovery,
        process: None,
        waits,
        source,
        identity,
        server,
        policy,
        instance,
        caller_session: opened.owner.caller_session.clone(),
        startup_reason: None,
    }, activate))
}
pub async fn serve(opened: OpenedOwner) -> Result<(), Box<dyn std::error::Error>> {
    let registry = Arc::new(DependencyRegistry::new());
    let fallback = opened.clone();
    let binding = match build(opened, registry.clone()).await {
        Ok(binding) => binding,
        Err(error) => {
            let reason = error.to_string();
            herder::qlog!("owner adapter startup unavailable cause={reason}");
            super::owner_unavailable::build_with_reason(fallback, registry.clone(), reason)?
        }
    };
    registry.configure(vec![binding.source.clone()])?;
    automation_driver::start(vec![binding.driver_owner()])?;
    super::owner_multi::serve_bindings(vec![binding]).await
}

#[cfg(test)]
mod status_tests {
    use super::bounded_status;

    #[test]
    fn terminal_failure_is_not_reported_as_idle() {
        assert_eq!(
            bounded_status(false, false, false, Some("failed")),
            "failed"
        );
        assert_eq!(
            bounded_status(false, false, true, Some("failed")),
            "running"
        );
    }

    #[test]
    fn permission_archive_and_idle_keep_their_precedence() {
        assert_eq!(
            bounded_status(true, false, true, Some("failed")),
            "needs_input"
        );
        assert_eq!(
            bounded_status(false, true, false, Some("failed")),
            "stopped"
        );
        assert_eq!(
            bounded_status(false, false, false, Some("completed")),
            "idle"
        );
    }
}
