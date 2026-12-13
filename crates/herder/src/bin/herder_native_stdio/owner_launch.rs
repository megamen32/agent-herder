//! Explicit single-principal local-owner composition. Never used by default.
use super::{native_reader::NativeReader, owner_policy::OwnerPolicy, scoped_profile::OpenedOwner};
use herder::store::Writer;
use herder::{
    adapters::codex::{
        connection::CodexInstance,
        control::RequestReceiptLookup,
        create::CodexCreateControl,
        read::{CodexReader, QuotaConfigReader},
    },
    application::automation_jobs::JobRegistry,
    application::{
        fleet::relay::Relay,
        scoped_stop::{
            BoundedFreshRootCreate, BoundedNativeHandoff, BoundedNativeInterrupt, InterruptAttempt,
            ScopeGenerationIssuer, ScopedAuthority, automation_driver,
            create_prompt::FreshSessionGrantPolicy,
            mcp_create::ScopedCreateApplication,
            mcp_deliver::ScopedDeliverApplication,
            mcp_read::{IndexObservationSlot, ScopedMessageReader, ScopedReadApplication},
            mcp_stop::ScopedStopApplication,
            mcp_task_server::{ScopedCreateResolver, ScopedTaskServer},
            process_automation::ProcessAutomationApplication,
            registration::BoundedSessionProbe,
            session_autopilot::SessionAutopilot,
            session_recovery::{
                RecoveryDiscovery, RecoveryListing, RecoveryPage, RecoveryRunner, SessionRecovery,
            },
            wait_automation::{DependencyRegistry, DependencySource, WaitAutomationApplication},
        },
        target::{RegistryUnavailable, SessionRefIssuer},
    },
    auth::identity::{
        Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource, VerifiedPrincipal,
    },
    domain::{
        adapter::{
            Admission, DispatchPlan, NativeReceipt, NativeSessionReader, Observation, ReadError,
            RequestKey, SendMode, SessionSnapshot, SubmitError,
        },
        address::{InstanceRef, NodeRef, SessionAddress, SessionRef},
    },
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
    workflows::WorkflowApplication,
    workflows::{
        CloudWorkflowCallback, WorkflowCompletionReader, WorkflowCreateResolver, WorkflowHost,
        WorkflowReadError,
    },
};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

pub(super) async fn start_workflow_hook_server(
    address: &str,
    secret_path: std::path::PathBuf,
    server: ScopedTaskServer,
) -> Result<(), Box<dyn std::error::Error>> {
    let listener = tokio::net::TcpListener::bind(address).await?;
    eprintln!("agent-herder workflow hooks listening on {address}");
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let server = server.clone();
            let secret_path = secret_path.clone();
            tokio::spawn(async move {
                if let Err(error) = handle_workflow_hook(stream, secret_path, server).await {
                    eprintln!("workflow hook request failed: {error}");
                }
            });
        }
    });
    Ok(())
}

async fn handle_workflow_hook(
    mut stream: tokio::net::TcpStream,
    secret_path: std::path::PathBuf,
    server: ScopedTaskServer,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use tokio::io::AsyncReadExt;

    let mut request = Vec::new();
    let header_end = loop {
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Err("empty webhook request".into());
        }
        request.extend_from_slice(&chunk[..read]);
        if request.len() > 2 * 1024 * 1024 {
            return Err("webhook request too large".into());
        }
        if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
    };
    let header_bytes = &request[..header_end];
    let header_text = std::str::from_utf8(header_bytes)?;
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().ok_or("missing request line")?;
    let mut request_parts = request_line.split_whitespace();
    if request_parts.next() != Some("POST") {
        return write_hook_response(&mut stream, 405, "method not allowed").await;
    }
    let path = request_parts.next().ok_or("missing request path")?;
    let source = path
        .strip_prefix("/hooks/")
        .filter(|value| !value.is_empty() && !value.contains('/') && !value.contains('?'))
        .ok_or("invalid webhook path")?
        .to_owned();
    let mut content_length = None;
    let mut signature = None;
    let mut event_name = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        match name.to_ascii_lowercase().as_str() {
            "content-length" => content_length = Some(value.trim().parse::<usize>()?),
            "x-hub-signature-256" => signature = Some(value.trim().to_owned()),
            "x-github-event" => event_name = Some(value.trim().to_owned()),
            _ => {}
        }
    }
    let content_length = content_length.ok_or("missing content length")?;
    if content_length > 1024 * 1024 {
        return Err("webhook body too large".into());
    }
    let body_start = header_end + 4;
    while request.len() < body_start + content_length {
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Err("truncated webhook body".into());
        }
        request.extend_from_slice(&chunk[..read]);
    }
    let body = &request[body_start..body_start + content_length];
    if source == "github" {
        let secret = fs::read(secret_path)?;
        let valid = signature
            .as_deref()
            .is_some_and(|value| herder::workflows::verify_github_signature(&secret, body, value));
        if !valid {
            return write_hook_response(&mut stream, 401, "invalid signature").await;
        }
    }
    let payload: serde_json::Value = serde_json::from_slice(body)?;
    let event = serde_json::json!({
        "source": source,
        "event": event_name.unwrap_or_else(|| "webhook".into()),
        "payload": payload,
    });
    let result = server
        .workflow_trigger(event)
        .await
        .ok_or("workflow trigger unavailable")?;
    let status = if result.is_error == Some(true) {
        500
    } else {
        200
    };
    let body = serde_json::to_string(&result)?;
    write_hook_response(&mut stream, status, &body).await
}

async fn write_hook_response(
    stream: &mut tokio::net::TcpStream,
    status: u16,
    body: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use tokio::io::AsyncWriteExt;
    let reason = match status {
        200 => "OK",
        401 => "Unauthorized",
        405 => "Method Not Allowed",
        _ => "Bad Request",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.shutdown().await?;
    Ok(())
}

pub(super) fn wait_registration_automation(
    session_ref: &str,
    request_key: &str,
    kind: &catalog::WaitKind,
    wake_message: &str,
) -> catalog::Request {
    let rule = match kind {
        catalog::WaitKind::Process { execution } => catalog::AutomationRule::ProcessCompletion {
            execution: execution.clone(),
            bindings: Vec::new(),
            wake_message: wake_message.to_owned(),
        },
        catalog::WaitKind::Session { session_ref } => catalog::AutomationRule::SessionCompletion {
            dependencies: vec![session_ref.clone()],
            wake_message: wake_message.to_owned(),
        },
        catalog::WaitKind::Timer { delay_ms } => catalog::AutomationRule::Timer {
            trigger: catalog::TimerTrigger::Delay { delay_ms: *delay_ms },
            wake_message: wake_message.to_owned(),
        },
        catalog::WaitKind::Slot { at_ms, grace_ms } => catalog::AutomationRule::Timer {
            trigger: catalog::TimerTrigger::Slot { at_ms: *at_ms, grace_ms: *grace_ms },
            wake_message: wake_message.to_owned(),
        },
        catalog::WaitKind::Cron { expression, timezone } => catalog::AutomationRule::CronSchedule {
            expression: expression.clone(),
            timezone: timezone.clone(),
            wake_message: wake_message.to_owned(),
        },
        catalog::WaitKind::File { path } => catalog::AutomationRule::FileObservation {
            path: path.clone(),
            wake_message: wake_message.to_owned(),
        },
        catalog::WaitKind::Url { url } => catalog::AutomationRule::UrlObservation {
            url: url.clone(),
            wake_message: wake_message.to_owned(),
        },
        catalog::WaitKind::WorkflowRun { run_id } => {
            catalog::AutomationRule::WorkflowRunCompletion {
                run_id: run_id.clone(),
                wake_message: wake_message.to_owned(),
            }
        }
        catalog::WaitKind::Webhook { source, event } => catalog::AutomationRule::WebhookEvent {
            source: source.clone(),
            event: event.clone(),
            token: Sha256::digest(
                serde_json::to_vec(&("wait-webhook-v1", session_ref, request_key))
                    .unwrap_or_default(),
            )
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
            wake_message: wake_message.to_owned(),
        },
    };
    catalog::Request::Automation(catalog::Automation::Create {
        session_ref: session_ref.to_owned(),
        request_key: request_key.to_owned(),
        rule,
    })
}

#[cfg(test)]
mod wait_registration_tests {
    use super::wait_registration_automation;
    use herder::mcp::catalog;

    #[test]
    fn maps_every_wait_kind_to_canonical_automation() {
        let cases = [
            (
                catalog::WaitKind::Process {
                    execution: catalog::ProcessExecution::Start {
                        scratch: None,
                        argv: vec!["true".into()],
                        cwd: "/tmp".into(),
                        deadline_unix_ms: None,
                        stop_grace_ms: None,
                    },
                },
                "process_completion",
            ),
            (
                catalog::WaitKind::Session { session_ref: "dependency".into() },
                "session_completion",
            ),
            (catalog::WaitKind::Timer { delay_ms: 10 }, "timer"),
            (catalog::WaitKind::Slot { at_ms: 10, grace_ms: Some(60_000) }, "timer"),
            (
                catalog::WaitKind::Cron {
                    expression: "* * * * *".into(),
                    timezone: "UTC".into(),
                },
                "cron_schedule",
            ),
            (
                catalog::WaitKind::File {
                    path: "/tmp/file".into(),
                },
                "file_observation",
            ),
            (
                catalog::WaitKind::Url {
                    url: "https://example.com".into(),
                },
                "url_observation",
            ),
            (
                catalog::WaitKind::WorkflowRun {
                    run_id: "run".into(),
                },
                "workflow_run_completion",
            ),
            (
                catalog::WaitKind::Webhook {
                    source: "source".into(),
                    event: Some("event".into()),
                },
                "webhook_event",
            ),
        ];

        for (kind, expected) in cases {
            let request = wait_registration_automation("session", "request", &kind, "wake");
            let catalog::Request::Automation(catalog::Automation::Create { rule, .. }) = request
            else {
                panic!("wait registration did not become automation");
            };
            assert_eq!(serde_json::to_value(&rule).unwrap()["kind"], expected);
        }

        let first = wait_registration_automation(
            "session",
            "request",
            &catalog::WaitKind::Webhook {
                source: "source".into(),
                event: None,
            },
            "wake",
        );
        let second = wait_registration_automation(
            "session",
            "request",
            &catalog::WaitKind::Webhook {
                source: "source".into(),
                event: None,
            },
            "wake",
        );
        assert_eq!(first, second);
        let catalog::Request::Automation(catalog::Automation::Create {
            rule: catalog::AutomationRule::WebhookEvent { token, .. },
            ..
        }) = first
        else {
            panic!("webhook registration did not become webhook automation");
        };
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
}

pub(super) struct Ids;
fn random_id() -> Result<String, ()> {
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|_| ())?;
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}
impl SessionRefIssuer for Ids {
    fn issue(&self) -> Result<SessionRef, RegistryUnavailable> {
        random_id()
            .map(|v| SessionRef(format!("session:{v}")))
            .map_err(|_| RegistryUnavailable)
    }
}
impl ScopeGenerationIssuer for Ids {
    fn issue(&self) -> Result<String, ()> {
        random_id()
    }
}
struct Control {
    create: Arc<CodexCreateControl>,
    reader: Arc<Mutex<CodexReader>>,
    database: std::path::PathBuf,
}
impl BoundedFreshRootCreate for Control {
    fn instance(&self) -> &InstanceRef {
        self.create.native_control().instance()
    }
    fn model_in_catalog(&self, model: &str) -> Result<bool, String> {
        self.create.native_control().model_in_catalog(model)
    }
    fn create_root_with_options(
        &self,
        k: &str,
        s: &str,
        options: &herder::application::scoped_stop::CodexCreateOptions,
    ) -> Result<SessionAddress, SubmitError> {
        self.create.create_root_with_options(k, s, options)
    }
    fn create_root_bounded(&self, k: &str, s: &str) -> Result<SessionAddress, SubmitError> {
        self.create.create_root_bounded(k, s)
    }
}
impl BoundedNativeHandoff for Control {
    fn preferred_delivery_mode(&self) -> Option<herder::domain::adapter::SendMode> {
        Some(herder::domain::adapter::SendMode::Start)
    }
    fn current_turn_settings(
        &self,
        address: &SessionAddress,
    ) -> Result<herder::domain::turn_settings::TurnSettings, SubmitError> {
        self.create.native_control().current_settings(address)
    }
    fn codex_turn_settings(&self) -> bool {
        true
    }
    fn submit_bounded_payload(
        &self,
        plan: DispatchPlan,
        payload: herder::domain::adapter::SendPayload<'_>,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        if plan.mode == herder::domain::adapter::SendMode::Queue {
            let control = self.create.share_native_control();
            let target = plan.target.clone();
            let message = payload.text.to_owned();
            let request_key = key.clone();
            let settings = payload.decided().cloned();
            let queued_plan = plan.clone();
            let database = self.database.clone();
            std::thread::Builder::new()
                .name("codex-queued-delivery".into())
                .spawn(move || {
                    let result = if control.wait_for_idle(&target).is_ok() {
                        let mut plan = queued_plan;
                        plan.mode = herder::domain::adapter::SendMode::Start;
                        plan.expected_turn = None;
                        control.submit_with_settings(
                            plan,
                            serde_json::json!([{"type":"text","text":message}]),
                            &request_key,
                            settings.as_ref(),
                        )
                    } else {
                        Err(SubmitError::DefinitelyNotSent { reason: "Codex queued delivery did not become idle".into() })
                    };
                    if let Ok(writer) = Writer::open_file(&database) {
                        let now = format!("{:?}", std::time::SystemTime::now());
                        let _ = match result {
                            Ok(admission) => {
                                let receipt = serde_json::json!({"native_id": admission.receipt.native_id});
                                Some(receipt).map(|receipt| {
                                    let _ = writer.connection().execute(
                                        "UPDATE intents SET state='admitted',native_receipt=json_set(native_receipt,'$.native_id',json_extract(?1,'$.native_id')),updated_at=?2 WHERE request_key=?3 AND native_receipt LIKE '%queued:%'",
                                        rusqlite::params![receipt.to_string(), now, request_key.0],
                                    );
                                })
                            }
                            Err(SubmitError::DefinitelyNotSent { reason }) => {
                                let _ = writer.connection().execute(
                                    "UPDATE intents SET state='rejected',updated_at=?1 WHERE request_key=?2 AND native_receipt LIKE '%queued:%'",
                                    rusqlite::params![now, request_key.0],
                                );
                                let _ = writer.connection().execute(
                                    "UPDATE tasks SET result_json=?1,updated_at=?2 WHERE task_id=(SELECT task_id FROM intents WHERE request_key=?3 AND native_receipt LIKE '%queued:%' LIMIT 1)",
                                    rusqlite::params![serde_json::json!({"outcome":"failed","reason":reason}).to_string(), now, request_key.0],
                                );
                                None
                            }
                            Err(_) => None,
                        };
                    }
                })
                .map_err(|error| SubmitError::DefinitelyNotSent {
                    reason: format!("failed to start queued Codex delivery: {error}"),
                })?;
            return Ok(Admission {
                receipt: NativeReceipt {
                    target: plan.target,
                    native_id: format!("queued:{}", key.0),
                },
            });
        }
        self.create.native_control().submit_with_settings(
            plan,
            serde_json::json!([{"type":"text","text":payload.text}]),
            key,
            payload.decided(),
        )
    }

    fn submit_bounded(
        &self,
        p: DispatchPlan,
        m: &str,
        k: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.create.native_control().submit_bounded(p, m, k)
    }
}
impl BoundedNativeInterrupt for Control {
    fn interrupt_exact(&self, target: &SessionAddress, native_turn_id: &str) -> InterruptAttempt {
        use herder::adapters::codex::control::InterruptOutcome;
        match self
            .create
            .native_control()
            .interrupt_exact(target, native_turn_id)
        {
            InterruptOutcome::Interrupted => InterruptAttempt::Interrupted,
            InterruptOutcome::DefinitelyNotSent { .. } => InterruptAttempt::DefinitelyNotSent,
            InterruptOutcome::OutcomeUnknown { .. } => InterruptAttempt::OutcomeUnknown,
        }
    }
}

impl BoundedSessionProbe for Control {
    fn instance(&self) -> &InstanceRef {
        self.create.native_control().instance()
    }

    fn harness(&self) -> &str {
        "codex"
    }

    fn probe_session(&self, native_session_id: &str) -> Result<SessionSnapshot, ()> {
        let target = SessionAddress {
            instance: BoundedSessionProbe::instance(self).clone(),
            native_session_id: native_session_id.to_owned(),
        };
        let thread = self
            .create
            .native_control()
            .read_snapshot_thread(&target)
            .map_err(|_| ())?;
        Ok(super::native_reader::snapshot_from_metadata(
            &target, &thread,
        ))
    }
}
impl RecoveryListing for Control {
    fn confirms_absence(&self, native_id: &str) -> bool {
        self.create
            .native_control()
            .confirms_missing_recovery_thread(native_id)
    }

    fn list_recent(&self, cursor: Option<&str>, limit: u32) -> Result<RecoveryPage, ReadError> {
        let page = self
            .reader
            .lock()
            .map_err(|_| ReadError("Codex reader unavailable".into()))?
            .list_recent_threads(cursor, limit)
            .map_err(|e| ReadError(e.to_string()))?;
        Ok(RecoveryPage {
            sessions: page
                .data
                .into_iter()
                .filter_map(|t| Some((t.id, t.updated_at?.checked_mul(1000)?)))
                .collect(),
            next_cursor: page.next_cursor,
        })
    }
}
struct OwnerNativeReader {
    control: Arc<Control>,
    reopened: Arc<NativeReader>,
}

pub(super) fn open_workflow_host(
    (database, jobs, legacy_owner): (&std::path::Path, Arc<JobRegistry>, bool),
    identity: ConnectionIdentity,
    (create, deliver): (Arc<dyn ApplicationPort>, Arc<dyn ApplicationPort>),
    create_resolver: Arc<dyn WorkflowCreateResolver>,
    reader: Arc<dyn WorkflowCompletionReader>,
    instance_ref: &str,
    workspace: &std::path::Path,
    native_exec: Option<Arc<herder::workflows::native_exec::NativeExec>>,
) -> std::io::Result<Arc<WorkflowApplication>> {
    let application = WorkflowApplication::open_with_jobs(database, jobs)?
        .with_legacy_jobs(legacy_owner)
        .with_host(WorkflowHost {
            identity,
            create,
            create_resolver: Some(create_resolver),
            deliver,
            mcp: Relay::configured().map(Arc::new),
            callback: Some(Arc::new(CloudWorkflowCallback)),
            reader,
            instance_ref: instance_ref.to_owned(),
            cwd: workspace.to_string_lossy().into_owned(),
            reads: std::sync::OnceLock::new(),
        });
    Ok(Arc::new(match native_exec {
        Some(native) => application.with_native_exec(native),
        None => application,
    }))
}

/// Native authorization comes from the same protected owner and runtime config
/// used by process automations. A workflow cannot choose a separate process pool.
pub(super) fn open_native_exec(
    config: Option<herder::workflows::native_policy::NativeExecConfig>,
    runtime: Option<&herder::application::process_bindings::ProcessRuntimeConfig>,
    owner: &Arc<OwnerPolicy>,
    authority: &Arc<ScopedAuthority>,
    identity: &ConnectionIdentity,
) -> io::Result<Option<Arc<herder::workflows::native_exec::NativeExec>>> {
    let Some(config) = config.filter(|c| c.enabled) else {
        return Ok(None);
    };
    let runtime = runtime.ok_or_else(|| {
        io::Error::other("exec_not_authorized: shared process runtime is not configured")
    })?;
    herder::process::isolation::trusted_executable(&runtime.worker).map_err(|_| {
        io::Error::other(
            "exec_not_authorized: process worker is not a trusted unprivileged executable",
        )
    })?;
    let path = std::env::var_os("HERDER_PROCESS_CONFIG")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| {
            io::Error::other("exec_not_authorized: missing trusted process configuration")
        })?;
    // The existing loader supplies the shared config. Native execution additionally
    // requires its file and ancestors to satisfy the protected-profile boundary.
    if path.canonicalize()? != path {
        return Err(io::Error::other(
            "exec_not_authorized: process config is not canonical",
        ));
    }
    let uid = unsafe { libc::geteuid() };
    for (index, ancestor) in path.ancestors().enumerate() {
        let m = fs::symlink_metadata(ancestor)?;
        if !trusted_config_ancestor(m.uid(), m.mode(), m.is_dir(), index, uid) {
            return Err(io::Error::other(
                "exec_not_authorized: untrusted process configuration path",
            ));
        }
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)?;
    let metadata = file.metadata()?;
    if !private_config_file(
        metadata.is_file(),
        metadata.nlink(),
        metadata.mode(),
        metadata.len(),
    ) {
        return Err(io::Error::other(
            "exec_not_authorized: process configuration must be a private regular file",
        ));
    }
    let parsed: herder::application::process_bindings::ProcessRuntimeConfig =
        serde_json::from_reader(file).map_err(io::Error::other)?;
    if serde_json::to_value(&parsed).map_err(io::Error::other)?
        != serde_json::to_value(runtime).map_err(io::Error::other)?
    {
        return Err(io::Error::other(
            "exec_not_authorized: process configuration changed during admission",
        ));
    }
    let private = vec![
        owner
            .db
            .parent()
            .ok_or_else(|| io::Error::other("missing authority directory"))?
            .to_path_buf(),
        path,
    ];
    let authority = Arc::clone(authority);
    let policy = herder::workflows::native_policy::NativeExecPolicy::new(
        config,
        &owner.principal.0,
        &owner.instance.node.0,
        &owner.instance.instance_id,
        &owner.generation,
        runtime,
        private,
    )
    .map_err(io::Error::other)?
    .with_authority_check(Arc::new(move || authority.read_snapshot().is_ok()));
    let store = herder::process::ExecutionStore::open(&runtime.execution_root, &runtime.node_ref)?;
    Ok(Some(Arc::new(
        herder::workflows::native_exec::NativeExec::new(
            store,
            runtime.worker.clone(),
            policy,
            identity.clone(),
            owner.instance.instance_id.clone(),
        ),
    )))
}

struct CodexWorkflowReader {
    messages: Arc<Mutex<CodexReader>>,
    control: Option<Arc<Control>>,
}

impl WorkflowCompletionReader for CodexWorkflowReader {
    fn mutation_finished(&self, native_session_id: &str, request_key: &str) -> bool {
        let Some(control) = &self.control else {
            return false;
        };
        let native = control.create.native_control();
        let target = SessionAddress {
            instance: native.instance().clone(),
            native_session_id: native_session_id.to_owned(),
        };
        native.request_finished(&target, &RequestKey(request_key.to_owned()))
    }

    fn completion(
        &self,
        native_session_id: &str,
        last_message_id: Option<&str>,
    ) -> Result<Option<herder::workflows::WorkflowCompletion>, String> {
        let observed = self.observe(native_session_id, None, last_message_id);
        match observed.read_error {
            Some(error) => Err(error.summary().into()),
            None => observed.outcome,
        }
    }

    fn observe(
        &self,
        native_session_id: &str,
        turn_id: Option<&str>,
        last_message_id: Option<&str>,
    ) -> herder::workflows::AskObservation {
        use herder::workflows::{AskObservation, codex_ask_observation};

        let Ok(mut reader) = self.messages.try_lock() else {
            return AskObservation::default();
        };
        let result = reader
            .read_workflow_turn(native_session_id, turn_id)
            .map_err(herder::workflows::workflow_read_error);
        match result {
            Ok(thread) => codex_ask_observation(&thread, turn_id, last_message_id),
            Err(error) => AskObservation {
                read_error: Some(error),
                ..AskObservation::default()
            },
        }
    }
}
#[cfg(test)]
#[path = "owner_recovery_receipt_tests.rs"]
mod receipt_tests;

#[cfg(test)]
mod workflow_reader_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn codex_workflow_read_timeout_is_reported() {
        let home = tempfile::tempdir().unwrap();
        let executable = home.path().join("codex");
        fs::write(&executable, "#!/usr/bin/python3\nimport json, os, sys\nfor line in sys.stdin:\n r=json.loads(line)\n if 'id' not in r: continue\n if r['method'] == 'initialize': print(json.dumps({'id':r['id'],'result':{'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}}), flush=True)\n else: sys.stdin.read()\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let mut messages = CodexReader::open(
            CodexInstance {
                instance_id: "test".into(),
                executable,
                code_home: home.path().into(),
                cwd: home.path().into(),
                socket_path: None,
            },
            Duration::from_secs(30),
        )
        .unwrap();
        messages.set_test_timeout(Duration::from_millis(300)); let reader = CodexWorkflowReader {
            messages: Arc::new(Mutex::new(messages)),
            control: None,
        };
        assert!(matches!(
            reader.observe("child", Some("turn"), None).read_error,
            Some(WorkflowReadError::Timeout)
        ));
    }
}

impl NativeSessionReader for OwnerNativeReader {
    async fn snapshot(&self, target: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        let thread = self
            .control
            .create
            .native_control()
            .read_delivery_snapshot(target)?;
        Ok(super::native_reader::snapshot_from_metadata(
            target, &thread,
        ))
    }
    async fn reconcile(&self, receipt: &NativeReceipt) -> Result<Observation, ReadError> {
        self.reopened.reconcile(receipt).await
    }

    async fn reconcile_admitted_recovery(
        &self,
        receipt: &NativeReceipt,
        key: &str,
    ) -> Result<Observation, ReadError> {
        self.reopened
            .reconcile_admitted_recovery(receipt, key)
            .await
    }

    async fn recover_admission(
        &self,
        target: &SessionAddress,
        key: &RequestKey,
    ) -> Result<Option<NativeReceipt>, ReadError> {
        match self
            .control
            .create
            .native_control()
            .lookup_request(target, key)
        {
            Ok(RequestReceiptLookup::Found(receipt)) => Ok(Some(receipt)),
            Ok(_) => Ok(None),
            Err(_) => Err(ReadError("Codex request correlation unavailable".into())),
        }
    }
}
struct SharedRead(Arc<Mutex<CodexReader>>);
impl ScopedMessageReader for SharedRead {
    fn read_index_observation(
        &mut self,
        address: &SessionAddress,
        deadline: std::time::Instant,
    ) -> Result<Option<serde_json::Value>, ()> {
        ScopedMessageReader::read_index_observation(
            &mut *self.0.try_lock().map_err(|_| ())?,
            address,
            deadline,
        )
    }
    fn read_message_snapshot(
        &mut self,
        a: &SessionAddress,
    ) -> Result<Option<Vec<serde_json::Value>>, ()> {
        ScopedMessageReader::read_message_snapshot(&mut *self.0.lock().map_err(|_| ())?, a)
    }
    fn read_workflow_turn(
        &mut self,
        address: &SessionAddress,
        expected_turn: Option<&str>,
    ) -> Result<Option<serde_json::Value>, WorkflowReadError> {
        ScopedMessageReader::read_workflow_turn(
            &mut *self
                .0
                .lock()
                .map_err(|_| WorkflowReadError::ConnectionUnavailable)?,
            address,
            expected_turn,
        )
    }

    fn read_messages(&mut self, a: &SessionAddress) -> Result<serde_json::Value, ()> {
        let mut r = self.0.lock().map_err(|_| ())?;
        ScopedMessageReader::read_messages(&mut *r, a)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeWaitRoute {
    ReturnBase,
    TryProcess,
    MergeProcessList,
    MergeProcessStatus,
}

fn native_wait_route(
    request: &catalog::Request,
    base: Option<&rmcp::model::CallToolResult>,
    process_configured: bool,
) -> NativeWaitRoute {
    if !process_configured || base.is_some_and(|result| result.is_error == Some(true)) {
        return NativeWaitRoute::ReturnBase;
    }
    match (request, base.is_some()) {
        (catalog::Request::Automation(catalog::Automation::List { .. }), true) => {
            NativeWaitRoute::MergeProcessList
        }
        (catalog::Request::Automation(catalog::Automation::WaitStatus { .. }), true) => {
            NativeWaitRoute::MergeProcessStatus
        }
        (
            catalog::Request::Automation(
                catalog::Automation::List { .. } | catalog::Automation::WaitStatus { .. },
            ),
            false,
        ) => NativeWaitRoute::ReturnBase,
        (_, false) => NativeWaitRoute::TryProcess,
        (_, true) => NativeWaitRoute::ReturnBase,
    }
}

fn merge_process_rules(
    mut base: rmcp::model::CallToolResult,
    extra: Option<rmcp::model::CallToolResult>,
) -> rmcp::model::CallToolResult {
    use rmcp::model::CallToolResult;
    use serde_json::{Value, json};
    let fail = || {
        CallToolResult::structured_error(json!({
            "code":"process_automation_unavailable","effect":"none",
        }))
    };
    let Some(extra) = extra else { return fail() };
    if extra.is_error == Some(true) {
        return extra;
    }
    let (Some(mut value), Some(extra)) = (base.structured_content.take(), extra.structured_content)
    else {
        return fail();
    };
    let (Some(base_complete), Some(process_complete), Some(add)) = (
        value.get("complete").and_then(Value::as_bool),
        extra.get("complete").and_then(Value::as_bool),
        extra.get("rules").and_then(Value::as_array),
    ) else {
        return fail();
    };
    if add
        .iter()
        .any(|row| row.get("kind").and_then(Value::as_str) != Some("process_completion"))
    {
        return fail();
    }
    let Some(rows) = value.get_mut("rules").and_then(Value::as_array_mut) else {
        return fail();
    };
    rows.extend(add.iter().cloned());
    value["complete"] = json!(base_complete && process_complete);
    value["process_gauges"] = json!(herder::application::process_diagnostics::list_gauges(
        add,
        process_complete
    ));
    CallToolResult::structured(value)
}

fn merge_process_status(
    base: rmcp::model::CallToolResult,
    extra: Option<rmcp::model::CallToolResult>,
) -> rmcp::model::CallToolResult {
    let extra = extra.unwrap_or_else(|| {
        rmcp::model::CallToolResult::structured_error(
            serde_json::json!({"code":"canonical_wait_unavailable","effect":"none"}),
        )
    });
    super::owner_opencode::merge_wait_status(base, extra)
}

async fn call_waits_and_process(
    identity: &ConnectionIdentity,
    request: catalog::Request,
    waits: &dyn ApplicationPort,
    process: Option<&dyn ApplicationPort>,
) -> Option<rmcp::model::CallToolResult> {
    let base = waits.call(identity, request.clone()).await;
    match native_wait_route(&request, base.as_ref(), process.is_some()) {
        NativeWaitRoute::ReturnBase => base,
        NativeWaitRoute::TryProcess => process?.call(identity, request).await,
        NativeWaitRoute::MergeProcessList => Some(merge_process_rules(
            base?,
            process?.call(identity, request).await,
        )),
        NativeWaitRoute::MergeProcessStatus => Some(merge_process_status(
            base?,
            process?.call(identity, request).await,
        )),
    }
}

#[cfg(test)]
#[path = "owner_launch_process_tests.rs"]
mod process_composition_tests;

struct OwnerApp {
    models: super::owner_policy::models::Reader,
    quota_config: QuotaConfigReader,
    workspace: std::path::PathBuf,
    code_home: std::path::PathBuf,
    metadata_inventory_home: Option<std::path::PathBuf>,
    authority: Arc<ScopedAuthority>,
    instance: InstanceRef,
    grants: Vec<Grant>,
    policy: Arc<OwnerPolicy>,
    messages: Arc<Mutex<CodexReader>>,
    index_observation: IndexObservationSlot,
    reader: Arc<OwnerNativeReader>,
    create: Arc<dyn ApplicationPort>,
    deliver: Arc<dyn ApplicationPort>,
    resources: Option<Arc<dyn ApplicationPort>>,
    interrupt: Arc<Control>,
    waits: Arc<WaitAutomationApplication>,
    process: Option<Arc<ProcessAutomationApplication>>,
    autopilot: Option<Arc<SessionAutopilot>>,
    workflows: Arc<WorkflowApplication>,
}
impl ApplicationPort for OwnerApp {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if let catalog::Request::HumanRequest(op @ catalog::HumanRequest::Get { .. }) = request
            {
                return Some(
                    super::owner_opencode::human_request::call(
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
                super::owner_reads::indexed_call(identity, &request, &self.policy, &self.instance)
            {
                return Some(result);
            }
            if let catalog::Request::Session(catalog::Session::Messages { session_ref, .. }) =
                &mut request
            {
                match super::owner_reads::authorize_reference(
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
                    catalog::Request::JobList(input) => Some(input.limit),
                    _ => None,
                };
                let read_request = match &request {
                    catalog::Request::JobList(input) => {
                        catalog::Request::JobList(catalog::JobList {
                            instance_ref: input.instance_ref.clone(),
                            limit: None,
                        })
                    }
                    _ => request.clone(),
                };
                let workflow_response = self
                    .workflows
                    .call_jobs(identity, read_request.clone())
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
                        let response = jobs.call(identity, read_request).await?;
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
            if let catalog::Request::Export(catalog::Export::Export {
                session_ref,
                format,
                options,
            }) = &request
            {
                use rmcp::model::CallToolResult;
                use serde_json::json;
                let exported = (|| {
                    super::transcript_archive::validate(options)?;
                    if options
                        .host_id
                        .as_deref()
                        .is_some_and(|host| host != self.instance.node.0)
                    {
                        return Err("owner_profile_mismatch");
                    }
                    let (canonical, address, _) = super::owner_reads::authorize_reference(
                        identity,
                        &self.policy,
                        &self.instance,
                        session_ref,
                    )?;
                    if *format == catalog::ExportFormat::Common {
                        return Err("unsupported_format");
                    }
                    let index_revision = super::owner_reads::observation_revision(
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
                    let bytes = super::transcript_archive::rollout(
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
                    let raw = json!({"lineage":super::owner_reads::export_lineage(identity,&self.policy,&canonical)?,"source":{"kind":"native-file","location":path,"format":"jsonl"},"complete":true,"timestampCoverage":"native","currentTask":thread["currentTask"],"lastActivityAt":thread["updatedAt"].as_i64().and_then(|s|s.checked_mul(1000))});
                    let mut result = super::transcript_archive::Archive {
                        workspace: &self.workspace,
                        harness: "codex",
                        host: &self.instance.node.0,
                        id: &address.native_session_id,
                        session_ref: &canonical.0,
                    }
                    .save(&bytes, &raw, status, options)?;
                    if !options.observation_only && let Some(expected) = &index_revision {
                        super::owner_reads::observe_transcript_at(identity, &self.policy, &canonical, &bytes, true, expected);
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
                                        .filter(|p| !matches!(p.as_str(), "openai" | "codex"))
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
            if let Some(result) = super::owner_reads::native_search(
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
                    let bytes = super::transcript_archive::rollout(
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
            if let Some(result) = super::owner_reads::codex_registered_list(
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
                return Some(super::owner_codex_inventory::list(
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
            if let Some(result) = self.policy.discover_instance(identity, &request, None) {
                return Some(result);
            }
            if let Some(result) = super::owner_registration::call(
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
                return super::owner_opencode::deliver_to_owner(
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

fn trusted_config_ancestor(owner: u32, mode: u32, directory: bool, index: usize, uid: u32) -> bool {
    (owner == uid || owner == 0) && mode & 0o022 == 0 && (index == 0 || directory)
}

fn private_config_file(regular: bool, links: u64, mode: u32, bytes: u64) -> bool {
    regular && links == 1 && mode & 0o077 == 0 && bytes <= 65_536
}

fn combined_job_list(
    owner: &serde_json::Value,
    workflows: &serde_json::Value,
    limit: Option<u32>,
) -> serde_json::Value {
    let mut records = std::collections::BTreeMap::new();
    for record in [owner, workflows]
        .into_iter()
        .filter_map(serde_json::Value::as_array)
        .flatten()
    {
        if let Some(id) = record["id"].as_str() {
            records.insert(id, record.clone());
        }
    }
    let mut records: Vec<_> = records.into_values().collect();
    records.sort_by_key(|record| std::cmp::Reverse(record["created_at_ms"].as_u64().unwrap_or(0)));
    if let Some(limit) = limit {
        records.truncate(limit as usize);
    }
    serde_json::json!(records)
}

#[cfg(test)]
mod native_boundary_tests {
    use super::*;

    #[test]
    fn native_config_boundary_decisions_are_pure() {
        for (owner, mode, directory, index, expected) in [
            (1001, 0o700, true, 1, true),
            (0, 0o755, true, 1, true),
            (1002, 0o700, true, 1, false),
            (1001, 0o770, true, 1, false),
            (1001, 0o600, false, 1, false),
            (1001, 0o600, false, 0, true),
        ] {
            assert_eq!(
                trusted_config_ancestor(owner, mode, directory, index, 1001),
                expected
            );
        }
        for (regular, links, mode, bytes, expected) in [
            (true, 1, 0o600, 65_536, true),
            (true, 1, 0o600, 65_537, false),
            (true, 2, 0o600, 10, false),
            (false, 1, 0o600, 10, false),
            (true, 1, 0o644, 10, false),
        ] {
            assert_eq!(private_config_file(regular, links, mode, bytes), expected);
        }
    }

    #[test]
    fn native_job_alias_merge_preserves_both_registries_and_applies_one_limit() {
        let owner = serde_json::json!([{"id":"legacy","created_at_ms":1},{"id":"shared","created_at_ms":2}]);
        let workflow = serde_json::json!([{"id":"native","created_at_ms":3},{"id":"shared","created_at_ms":2,"workflow":true}]);
        let all = combined_job_list(&owner, &workflow, None);
        assert_eq!(all.as_array().unwrap().len(), 3);
        assert_eq!(all[0]["id"], "native");
        assert_eq!(all[1]["workflow"], true);
        assert_eq!(
            combined_job_list(&owner, &workflow, Some(1)),
            serde_json::json!([all[0]])
        );
        assert_eq!(
            combined_job_list(&owner, &workflow, Some(0)),
            serde_json::json!([])
        );
    }
}
pub async fn serve(opened: OpenedOwner) -> Result<(), Box<dyn std::error::Error>> {
    if opened.owner.is_extra_harness() {
        return super::owner_multi::serve(vec![opened]).await;
    }
    if has_native_opencode_binding(&opened.owner) {
        return super::owner_native_opencode::serve(opened).await;
    }
    // Codex profiles may retain an AHAP field for older manifests, but their
    // exact native executable/profile binding is now consumed directly by the
    // Rust app-server adapter. Both forms of browser runner use the AHAP port.
    if !opened.owner.has_native_codex_binding() && opened.owner.has_ahap_runner() {
        return super::owner_opencode::serve(opened).await;
    }
    let registry = Arc::new(DependencyRegistry::new());
    let fallback = opened.clone();
    let harness = opened.owner.kind.clone();
    let instance = opened.owner.instance.clone();
    let binding = match build_with_registry(opened, registry.clone()) {
        Ok(binding) => binding,
        Err(error) => {
            let reason = error.to_string();
            eprintln!(
                "owner adapter startup unavailable harness={harness} instance={instance} cause={reason}"
            );
            super::owner_unavailable::build_with_reason(fallback, registry.clone(), reason)?
        }
    };
    registry.configure(vec![binding.source.clone()])?;
    automation_driver::start(vec![binding.driver_owner()])?;
    super::owner_multi::serve_bindings(vec![binding]).await
}

/// Run the protected native owner under an OS supervisor without an MCP transport.
pub async fn run_recovery(opened: OpenedOwner) -> Result<(), Box<dyn std::error::Error>> {
    use tokio::signal::unix::{SignalKind, signal};

    let owner = &opened.owner;
    if owner
        .codex_recovery
        .as_ref()
        .is_none_or(|profile| profile.runner != RecoveryRunner::Service)
    {
        return Err("Codex recovery service requires codex_recovery.runner=service".into());
    }
    let code_home = Path::new(&owner.ahap_env["CODEX_HOME"]).canonicalize()?;
    let directory = code_home.metadata()?;
    if !directory.is_dir()
        || directory.uid() != unsafe { libc::geteuid() }
        || directory.mode() & 0o077 != 0
    {
        return Err("Codex recovery service requires a private Codex home".into());
    }
    let lock = code_home.join(".agent-herder-codex-recovery.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&lock)?;
    let metadata = file.metadata()?;
    let _owner =
        herder::application::target_gate::acquire_pinned(&lock, metadata.dev(), metadata.ino())
            .map_err(|error| {
                if error.kind() == io::ErrorKind::WouldBlock {
                    io::Error::new(error.kind(), "Codex recovery service is already running")
                } else {
                    error
                }
            })?;
    drop(file);

    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let binding = build(opened, RecoveryRunner::Service)?;
    let recovery = binding
        .session_recovery
        .as_ref()
        .ok_or("Codex recovery is not configured")?;
    let owner =
        automation_driver::AutomationOwner::new(binding.identity.clone(), vec![recovery.clone()]);
    let shutdown = async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    };
    automation_driver::start_until_shutdown(vec![owner], shutdown)?.await?;
    drop(binding);
    Ok(())
}

fn build(
    opened: OpenedOwner,
    runner: RecoveryRunner,
) -> Result<super::owner_opencode::BoundOwner, Box<dyn std::error::Error>> {
    let registry = Arc::new(DependencyRegistry::new());
    let binding = build_owner(opened, registry.clone(), runner)?;
    registry.configure(vec![binding.source.clone()])?;
    Ok(binding)
}

pub fn build_with_registry(
    opened: OpenedOwner,
    registry: Arc<DependencyRegistry>,
) -> Result<super::owner_opencode::BoundOwner, Box<dyn std::error::Error>> {
    build_owner(opened, registry, RecoveryRunner::Mcp)
}

fn build_owner(
    opened: OpenedOwner,
    registry: Arc<DependencyRegistry>,
    runner: RecoveryRunner,
) -> Result<super::owner_opencode::BoundOwner, Box<dyn std::error::Error>> {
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
    let reopened = Arc::new(NativeReader::open(
        process.clone(),
        instance.clone(),
        timeout,
    )?);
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
        existing_sessions: Vec::new(),
        principal,
        instance: instance.clone(),
        harness: "codex".into(),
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
    let native_exec = open_native_exec(
        opened.owner.native_exec.clone(),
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
        "codex".into(),
        policy.principal.clone(),
        grants.clone(),
        policy.clone(),
        reopened,
    ));
    let handoff = opened
        .owner
        .codex_recovery
        .as_ref()
        .and_then(|profile| profile.legacy_handoff.clone());
    let workflow_jobs = Arc::new(WorkflowApplication::open_jobs(&policy.db)?);
    let waits = Arc::new(
        WaitAutomationApplication::new(
            source.clone(),
            registry,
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
        (&policy.db, workflow_jobs, opened.legacy_workflow_owner),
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
    workflows.start_tick();
    let app = Arc::new(OwnerApp {
        models: super::owner_policy::models::Reader::new(
            super::owner_policy::models::Source::codex(catalog_process, timeout),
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
    // The sandbox reads herder through this owner application under the owner identity.
    let _ = workflows.attach_reads(app.clone());
    let app = super::owner_coordination::mount(app, &instance.node.0, authority.caller_session());
    let server = ScopedTaskServer::new(identity.clone(), grants, authority, app)
        .with_request_limit(opened.owner.request_limit)
        .with_owner_label(instance.instance_id.clone())
        .with_create_queue(create)
        .with_saturated_stop_hold()
        .with_create_policy(policy.clone())
        .with_reconciler(reconciler);
    Ok(super::owner_opencode::BoundOwner {
        callback_mode: Some(catalog::DeliveryMode::Start),
        callback_control: Some(super::owner_opencode::CallbackCodex {
            control: control.create.share_native_control(),
            reader: control.reader.clone(),
        }),
        callback_events: None,
        adapter_available: true,
        workflow_engine: true,
        legacy_workflow_owner: opened.legacy_workflow_owner,
        autopilot,
        process,
        harness: "codex".into(),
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

fn codex_process(
    owner: &super::scoped_profile::OwnerProfile,
    instance: &InstanceRef,
) -> Result<CodexInstance, Box<dyn std::error::Error>> {
    let binding = owner
        .ahap_env
        .get("AHAP_CODEX_BIN")
        .zip(owner.ahap_env.get("CODEX_HOME"))
        .zip(owner.ahap_env.get("AHAP_CODEX_CWD"));
    let (executable, code_home, cwd) = match binding {
        Some(((executable, code_home), cwd)) if owner.kind == "codex" => {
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

pub(super) fn has_native_opencode_binding(owner: &super::scoped_profile::OwnerProfile) -> bool {
    owner.kind == "opencode" && owner.ahap_script.is_none() && owner.ahap_base_url.is_some()
}
