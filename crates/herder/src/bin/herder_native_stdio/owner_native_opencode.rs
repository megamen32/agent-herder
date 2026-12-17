//! Trusted Rust owner composition for one native OpenCode HTTP instance.
//!
//! The adapter ports remain asynchronous. The scoped application boundary is
//! synchronous for bounded native admission, so this module creates one fresh
//! runtime per bounded call and keeps all retry/no-replay decisions in the
//! existing Rust application layer.

use super::{
    owner_launch::open_workflow_host, owner_opencode::BoundOwner, owner_policy::OwnerPolicy,
    scoped_profile::OpenedOwner,
};
use herder::{
    adapters::opencode::{
        connection::{OpenCodeAuth, OpenCodeConnection},
        control::{InterruptOutcome, OpenCodeSessionControl, WAIT_WAKE_PREFIX},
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
            session_recovery::{RecoveryDiscovery, RecoveryListing, RecoveryPage, SessionRecovery},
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
        AskObservation, WorkflowApplication, WorkflowCompletion, WorkflowCompletionReader,
        take_unseen_completion, workflow_read_error,
    },
};
use serde_json::json;
use std::{
    future::Future,
    sync::{Arc, Mutex},
};

#[derive(Clone)]
struct NativeControl {
    automation: bool,
    create: OpenCodeCreateControl,
    control: OpenCodeSessionControl,
}

impl NativeControl {
    fn block<T>(&self, future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("native OpenCode runtime")
            .block_on(future)
    }
}

fn block_on<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("native OpenCode runtime")
        .block_on(future)
}

fn thread_block_on<T: Send>(future: impl Future<Output = T> + Send) -> T {
    std::thread::scope(|scope| {
        scope
            .spawn(|| block_on(future))
            .join()
            .expect("native OpenCode I/O thread")
    })
}

impl BoundedNativeHandoff for NativeControl {
    fn submit_bounded(
        &self,
        plan: herder::domain::adapter::DispatchPlan,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, herder::domain::adapter::SubmitError> {
        // Scoped delivery invokes this synchronous handoff inside its snapshot runtime.
        // The gate has already checked the durable wait or canonical key binding.
        if key.0.starts_with(WAIT_WAKE_PREFIX) || (self.automation && key.0.starts_with(herder::domain::auto_continue::KEY)) || DeliveryKeyRegistry::applies(&key.0) {
            return thread_block_on(
                self.control
                    .submit_automatic_continuation(plan, message, key),
            );
        }
        thread_block_on(self.control.submit(plan, message, key))
    }
}

impl RecoveryControl for NativeControl {
    fn harness(&self) -> &'static str {
        "opencode"
    }

    fn instance(&self) -> &InstanceRef {
        self.control.connection().instance()
    }

    fn mode(&self) -> SendMode {
        SendMode::Queue
    }

    fn read_boundary(
        &self,
        target: &SessionAddress,
    ) -> Result<Option<RecoveryBoundary>, ReadError> {
        self.block(self.control.read_recovery_boundary(target))
    }

    fn quota(&self, _provider: &str, _cwd: &str, _reserve: u8) -> Option<bool> {
        None
    }

    fn credential(&self, provider: &str, model: &str, cwd: &str) -> Option<RecoveryCredential> {
        self.block(self.control.recovery_credential(provider, model, cwd))
    }

    fn supports_alternate(
        &self,
        target: &SessionAddress,
        boundary: &RecoveryBoundary,
        route: &RecoveryRoute,
    ) -> bool {
        target.instance == *self.control.connection().instance()
            && !route.provider.is_empty()
            && route
                .model
                .as_deref()
                .is_some_and(|model| !model.is_empty())
            && (route.provider != boundary.provider || route.model != boundary.model)
    }

    fn submit(
        &self,
        target: &SessionAddress,
        boundary: &RecoveryBoundary,
        route: &RecoveryRoute,
        permit: RecoveryPermit<'_>,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.block(
            self.control
                .submit_recovery(target, boundary, route, permit, message, key),
        )
    }
}

impl BoundedSessionProbe for NativeControl {
    fn instance(&self) -> &InstanceRef {
        self.control.connection().instance()
    }

    fn harness(&self) -> &str {
        "opencode"
    }

    fn probe_session(&self, native_session_id: &str) -> Result<SessionSnapshot, ()> {
        let control = self.control.clone();
        let target = SessionAddress {
            instance: control.connection().instance().clone(),
            native_session_id: native_session_id.to_owned(),
        };
        thread_block_on(async move {
            let reader = NativeReader {
                reader: OpenCodeSessionReader::new(control.connection().clone()),
                recovery: control,
                index_owner: None,
            };
            reader.snapshot(&target).await
        })
        .map_err(|_| ())
    }
}

impl RecoveryListing for NativeControl {
    fn confirms_absence(&self, native_id: &str) -> bool {
        let reader = OpenCodeSessionReader::new(self.control.connection().clone());
        let native_id = native_id.to_owned();
        thread_block_on(async move { reader.confirms_missing_session(&native_id).await })
    }

    fn list_recent(&self, cursor: Option<&str>, limit: u32) -> Result<RecoveryPage, ReadError> {
        let reader = OpenCodeSessionReader::new(self.control.connection().clone());
        let page =
            self.block(reader.list_recent_sessions("herder-owner-recovery-list", cursor, limit))?;
        Ok(RecoveryPage {
            sessions: page
                .sessions
                .into_iter()
                .filter(|s| {
                    s.time.archived.is_none() && s.time.updated.is_finite() && s.time.updated > 0.
                })
                .map(|s| (s.address.native_session_id, s.time.updated as u64))
                .collect(),
            next_cursor: page.next,
        })
    }
}

impl BoundedFreshRootCreate for NativeControl {
    fn create_root_with_options(
        &self,
        key: &str,
        _spec: &str,
        options: &herder::application::scoped_stop::CodexCreateOptions,
    ) -> Result<SessionAddress, SubmitError> {
        let mut body = json!({});
        if let Some(name) = &options.name {
            body["title"] = json!(name);
        }
        if let Some(cwd) = &options.cwd {
            body["location"] = json!({"directory":cwd});
        }
        if let Some(model) = &options.model {
            let Some((provider, id)) = model.split_once('/') else {
                return Err(SubmitError::DefinitelyNotSent {
                    reason: "expected provider/model".into(),
                });
            };
            body["model"] = json!({"providerID":provider,"id":id});
        }
        self.create_root_bounded(key, &body.to_string())
    }
    fn instance(&self) -> &InstanceRef {
        self.create.instance()
    }

    fn create_root_bounded(
        &self,
        request_key: &str,
        specification: &str,
    ) -> Result<SessionAddress, herder::domain::adapter::SubmitError> {
        match thread_block_on(self.create.create_once(request_key, specification)) {
            NativeCreateOutcome::Confirmed {
                instance,
                native_session_id,
                ..
            } => Ok(SessionAddress {
                instance,
                native_session_id,
            }),
            NativeCreateOutcome::DefinitelyNotSent { reason } => {
                Err(herder::domain::adapter::SubmitError::DefinitelyNotSent { reason })
            }
            NativeCreateOutcome::Unknown => {
                Err(herder::domain::adapter::SubmitError::OutcomeUnknown {
                    receipt: None,
                    reason: "OpenCode create outcome is unknown".into(),
                })
            }
        }
    }
}

impl BoundedNativeInterrupt for NativeControl {
    fn interrupt_exact(&self, target: &SessionAddress, native_turn_id: &str) -> InterruptAttempt {
        match self.block(
            self.control
                .interrupt_session(target, native_turn_id.to_owned()),
        ) {
            InterruptOutcome::Interrupted => InterruptAttempt::Interrupted,
            InterruptOutcome::DefinitelyNotSent { .. } => InterruptAttempt::DefinitelyNotSent,
            InterruptOutcome::OutcomeUnknown { .. } => InterruptAttempt::OutcomeUnknown,
        }
    }
}

#[derive(Clone)]
struct NativeReader {
    reader: OpenCodeSessionReader,
    recovery: OpenCodeSessionControl,
    index_owner: Option<(ConnectionIdentity, Arc<OwnerPolicy>)>,
}

impl NativeReader {
    fn observation_revision(
        &self,
        native_session_id: &str,
    ) -> Option<(SessionRef, herder::search::messages::ObservationRevision)> {
        let (identity, policy) = self.index_owner.as_ref()?;
        let (session, _, _) = super::owner_reads::authorize_reference(
            identity,
            policy,
            &policy.instance,
            native_session_id,
        )
        .ok()?;
        let revision = super::owner_reads::observation_revision(identity, policy, &session).ok()?;
        Some((session, revision))
    }

    fn observe_messages(
        &self,
        stamp: Option<&(SessionRef, herder::search::messages::ObservationRevision)>,
        messages: &[OpenCodeMessage],
    ) {
        let (Some((identity, policy)), Some((session, revision))) = (&self.index_owner, stamp)
        else {
            return;
        };
        let rows: Vec<_> = messages
            .iter()
            .filter_map(|message| serde_json::to_value(message).ok())
            .collect();
        let rows = herder::search::observation::message_observations(&rows);
        super::owner_reads::observe_messages_at(identity, policy, session, &rows, false, revision);
    }

    fn capability(name: &str, supported: Support) -> Capability {
        Capability {
            name: name.into(),
            version: CapabilityVersion {
                adapter_version: "rust-opencode".into(),
                capability_version: "1".into(),
            },
            supported,
            available: Availability::Available,
            authorized: Authorization::Authorized,
        }
    }

    async fn messages(
        &self,
        target: &SessionAddress,
    ) -> Result<OpenCodeSessionMessages, ReadError> {
        self.reader
            .get_session_messages(target, "herder-owner-messages")
            .await
            .map_err(|error| ReadError(error.0))
    }
}

impl NativeSessionReader for NativeReader {
    async fn snapshot(&self, target: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        let session = self
            .reader
            .get_session(target, "herder-owner-snapshot")
            .await
            .map_err(|error| ReadError(error.0))?;
        let activity = match session.time.is_busy() {
            Some(true) => SessionActivity::Busy {
                turn_id: "opencode-active".into(),
            },
            Some(false) => SessionActivity::Idle,
            None => SessionActivity::Unknown,
        };
        Ok(SessionSnapshot {
            address: target.clone(),
            human_stop: false,
            activity,
            capabilities: vec![
                Self::capability("deliver.current", Support::Unsupported),
                Self::capability("deliver.queue", Support::Supported),
                Self::capability("deliver.start", Support::Unsupported),
            ],
        })
    }

    async fn reconcile(&self, receipt: &NativeReceipt) -> Result<Observation, ReadError> {
        let found = if receipt.native_id.starts_with("msg_herderauto") {
            self.recovery.reconcile_recovery_receipt(receipt).await?
        } else {
            let messages = self.messages(&receipt.target).await?;
            messages
                .messages
                .iter()
                .any(|message| message.id == receipt.native_id)
        };
        Ok(if found {
            Observation::Confirmed {
                receipt: receipt.clone(),
            }
        } else {
            Observation::Unknown {
                receipt: receipt.clone(),
            }
        })
    }

    async fn recover_admission(
        &self,
        target: &SessionAddress,
        key: &RequestKey,
    ) -> Result<Option<NativeReceipt>, ReadError> {
        if !key.0.starts_with("opencode-recovery:")
            && !key.0.starts_with(WAIT_WAKE_PREFIX) && !key.0.starts_with(herder::domain::auto_continue::KEY)
            && !DeliveryKeyRegistry::applies(&key.0)
        {
            return Ok(None);
        }
        self.recovery.recover_recovery_admission(target, key).await
    }
}

impl herder::application::scoped_stop::wait_automation::NativeTurnReader for NativeReader {
    fn check_automatic_continuation(
        &self,
    ) -> Option<herder::application::scoped_stop::wait_automation::ContinuationCheck<'_>> {
        Some(Box::pin(async {
            self.recovery
                .connection()
                .read_api()
                .await
                .map(|api| api.has_synthetic_queue)
                .map_err(|_| "automatic_continuation_unavailable")
        }))
    }

    fn current_turn(
        &self,
        target: &SessionAddress,
    ) -> Result<Option<herder::application::scoped_stop::NativeTurn>, ReadError> {
        let stamp = self.observation_revision(&target.native_session_id);
        let reader = self.reader.clone();
        let target = target.clone();
        let (session, messages) = thread_block_on(async move {
            let session = reader.get_session(&target, "herder-owner-turn").await?;
            let messages = reader.workflow_turn_messages(&target).await?;
            Ok::<_, ReadError>((session, messages))
        })?;
        self.observe_messages(stamp.as_ref(), &messages.messages);
        Ok(opencode_native_turn(
            &messages.messages,
            session.time.busy.is_some(),
            None,
        ))
    }

    fn observed_turn(
        &self,
        target: &SessionAddress,
        turn_id: &str,
    ) -> Result<Option<herder::application::scoped_stop::NativeTurn>, ReadError> {
        let stamp = self.observation_revision(&target.native_session_id);
        let reader = self.reader.clone();
        let target = target.clone();
        let enrolled_turn = turn_id.to_owned();
        let (session, messages) = thread_block_on(async move {
            let session = reader
                .get_session(&target, "herder-owner-observed-turn")
                .await?;
            let messages = reader
                .workflow_messages_through(&target, Some(&enrolled_turn))
                .await?;
            Ok::<_, ReadError>((session, messages))
        })?;
        self.observe_messages(stamp.as_ref(), &messages.messages);
        Ok(opencode_native_turn(
            &messages.messages,
            session.time.busy.is_some(),
            Some(turn_id),
        ))
    }
}

fn opencode_native_turn(
    messages: &[herder::adapters::opencode::read::OpenCodeMessage],
    busy: bool,
    enrolled_turn: Option<&str>,
) -> Option<herder::application::scoped_stop::NativeTurn> {
    use herder::application::scoped_stop::{NativeTurn, NativeTurnStatus};

    let user = messages
        .iter()
        .filter(|message| {
            message.role == "user" && enrolled_turn.is_none_or(|turn_id| message.id == turn_id)
        })
        .max_by(|a, b| {
            a.created
                .total_cmp(&b.created)
                .then_with(|| a.id.cmp(&b.id))
        })?;
    let next_user = messages
        .iter()
        .filter(|message| message.role == "user" && message.created > user.created)
        .map(|message| message.created)
        .min_by(f64::total_cmp);
    let belongs_to_turn = |message: &&herder::adapters::opencode::read::OpenCodeMessage| {
        message.created >= user.created
            && match message.parent_id.as_deref() {
                Some(parent) => parent == user.id,
                None => next_user.is_none_or(|created| message.created < created),
            }
    };
    let turn = messages.iter().filter(belongs_to_turn);
    let assistant = turn
        .clone()
        .filter(|message| message.role == "assistant")
        .max_by(|a, b| {
            a.created
                .total_cmp(&b.created)
                .then_with(|| a.id.cmp(&b.id))
        });
    let terminal = assistant.filter(|message| {
        (message.phase == Some("stop") || (message.completed.is_some() && message.error.is_some()))
            && !turn.clone().any(|message| message.running_tool)
    });
    let status = match terminal {
        Some(message) if message.error.is_some() => NativeTurnStatus::Failed,
        Some(_) => NativeTurnStatus::Completed,
        None if busy => NativeTurnStatus::Running,
        None => return None,
    };
    let failure = terminal
        .and_then(|message| message.error.as_ref())
        .map(opencode_failure);
    Some(NativeTurn {
        turn_id: user.id.clone(),
        status,
        last_assistant: terminal
            .map(|message| message.text.trim().to_owned())
            .filter(|text| !text.is_empty()),
        failure,
    })
}

fn opencode_failure(error: &serde_json::Value) -> String {
    let details = herder::application::provider_failure::describe(error);
    let code = details["class"].as_str().unwrap_or("failed");
    let message = details["message"]
        .as_str()
        .filter(|message| !message.is_empty())
        .unwrap_or("failed");
    format!("FAILED ({code}): {message}")
}

struct MessageReader(Arc<Mutex<NativeReader>>);

impl ScopedMessageReader for MessageReader {
    fn supports_native_pagination(&self) -> bool {
        true
    }
    fn read_native_page(
        &mut self,
        target: &SessionAddress,
        cursor: &str,
    ) -> Result<Option<serde_json::Value>, ()> {
        let reader = self.0.lock().map_err(|_| ())?.clone();
        let target = target.clone();
        let cursor = cursor.to_owned();
        let messages = thread_block_on(async move {
            reader
                .reader
                .get_session_messages_page(&target, &cursor)
                .await
        })
        .map_err(|_| ())?;
        Ok(Some(
            json!({"messages":messages.messages,"next_cursor":messages.next}),
        ))
    }
    fn read_message_snapshot(
        &mut self,
        target: &SessionAddress,
    ) -> Result<Option<Vec<serde_json::Value>>, ()> {
        let reader = self.0.lock().map_err(|_| ())?.clone();
        let target = target.clone();
        let messages = thread_block_on(async move {
            let first = reader.reader.snapshot_messages(&target).await?;
            if first != reader.reader.snapshot_messages(&target).await? {
                return Err(ReadError("session changed during message snapshot".into()));
            }
            Ok(first)
        })
        .map_err(|_| ())?;
        messages
            .into_iter()
            .map(|message| serde_json::to_value(message).map_err(|_| ()))
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    }
    fn read_messages(&mut self, target: &SessionAddress) -> Result<serde_json::Value, ()> {
        let reader = self.0.lock().map_err(|_| ())?.clone();
        let target = target.clone();
        let messages =
            thread_block_on(async move { reader.messages(&target).await }).map_err(|_| ())?;
        Ok(json!({
            "messages": messages.messages,
            "next_cursor": messages.next,
            "complete": messages.next.is_none(),
        }))
    }
}

struct OwnerApp {
    models: super::owner_policy::models::Reader,
    workspace: std::path::PathBuf,
    authority: Arc<ScopedAuthority>,
    instance: InstanceRef,
    grants: Vec<Grant>,
    policy: Arc<OwnerPolicy>,
    reader: Arc<NativeReader>,
    messages: Arc<Mutex<NativeReader>>,
    create: Arc<dyn ApplicationPort>,
    deliver: Arc<dyn ApplicationPort>,
    interrupt: Arc<NativeControl>,
    waits: Arc<WaitAutomationApplication>,
    workflows: Arc<WorkflowApplication>,
}

impl WorkflowCompletionReader for NativeReader {
    fn harness(&self) -> &'static str {
        "opencode"
    }

    fn completion(
        &self,
        native_session_id: &str,
        last_message_id: Option<&str>,
    ) -> Result<Option<WorkflowCompletion>, String> {
        let observation = self.observe(native_session_id, None, last_message_id);
        match observation.read_error {
            Some(error) => Err(error.summary().into()),
            None => observation.outcome,
        }
    }

    fn observe(
        &self,
        native_session_id: &str,
        turn_id: Option<&str>,
        last_message_id: Option<&str>,
    ) -> AskObservation {
        let target = SessionAddress {
            instance: self.reader.instance().clone(),
            native_session_id: native_session_id.into(),
        };
        let stamp = self.observation_revision(native_session_id);
        let messages = thread_block_on(self.reader.workflow_turn_messages(&target));
        if let Ok(page) = &messages {
            self.observe_messages(stamp.as_ref(), &page.messages);
        }
        opencode_observation(messages, turn_id, last_message_id)
    }
}

fn opencode_observation(
    messages: Result<OpenCodeSessionMessages, ReadError>,
    turn_id: Option<&str>,
    last_message_id: Option<&str>,
) -> AskObservation {
    let messages = match messages {
        Ok(page) => page.messages,
        Err(error) => {
            return AskObservation {
                read_error: Some(workflow_read_error(error)),
                ..AskObservation::default()
            };
        }
    };
    let user = messages
        .iter()
        .filter(|message| message.role == "user")
        .max_by(|a, b| {
            a.created
                .total_cmp(&b.created)
                .then_with(|| a.id.cmp(&b.id))
        });
    if turn_id.is_some_and(|id| user.is_none_or(|user| user.id != id)) {
        return AskObservation::default();
    }
    let turn = messages
        .iter()
        .filter(|message| user.is_none_or(|user| message.created >= user.created));
    let final_message = turn
        .clone()
        .filter(|message| message.role == "assistant")
        .max_by(|a, b| {
            a.created
                .total_cmp(&b.created)
                .then_with(|| a.id.cmp(&b.id))
        });
    let activity = turn
        .clone()
        .map(|message| message.activity)
        .max_by(f64::total_cmp)
        .map(|time| time.to_string());
    let terminal_turn = final_message.is_some_and(|message| {
        message.phase == Some("stop") || (message.completed.is_some() && message.error.is_some())
    }) && !turn.clone().any(|message| message.running_tool);
    let last_assistant = final_message
        .filter(|_| terminal_turn)
        .map(|message| message.text.trim().to_owned());
    let outcome = match final_message.filter(|_| terminal_turn) {
        Some(message) if message.error.is_some() => {
            let error =
                herder::application::provider_failure::describe(message.error.as_ref().unwrap());
            Err(format!("OpenCode turn reported an error: {error}"))
        }
        Some(message) => Ok(take_unseen_completion(
            last_message_id,
            &message.id,
            last_assistant.clone().filter(|text| !text.is_empty()),
        )),
        None => Ok(None),
    };
    AskObservation {
        activity,
        last_assistant,
        terminal_turn,
        outcome,
        read_error: None,
    }
}

#[cfg(test)]
mod workflow_reader_tests {
    use super::*;
    use herder::{adapters::opencode::read::OpenCodeMessage, workflows::WorkflowReadError};

    fn message(
        id: &str,
        role: &str,
        text: &str,
        created: f64,
        phase: Option<&'static str>,
    ) -> OpenCodeMessage {
        OpenCodeMessage {
            id: id.into(),
            parent_id: None,
            input_message_ids: None,
            execution_turn_id: None,
            role: role.into(),
            text: text.into(),
            created,
            completed: None,
            partial: None,
            phase,
            running_tool: false,
            activity: created,
            error: None,
        }
    }

    #[test]
    fn observes_only_the_finished_assistant_message_of_the_requested_turn() {
        let mut page = OpenCodeSessionMessages {
            session_id: "ses_fixture".into(),
            previous: None,
            next: None,
            messages: vec![
                message("user", "user", "Answer", 1.0, None),
                message("intermediate", "assistant", "I will check", 2.0, None),
            ],
        };
        let observe = |page: &OpenCodeSessionMessages| {
            opencode_observation(Ok(page.clone()), Some("user"), None)
        };
        let intermediate = observe(&page);
        assert!(!intermediate.terminal_turn);
        assert!(intermediate.last_assistant.is_none());

        page.messages
            .insert(0, message("final", "assistant", "PONG", 3.0, Some("stop")));
        let finished = observe(&page);
        assert!(finished.terminal_turn);
        assert_eq!(finished.last_assistant.as_deref(), Some("PONG"));
        assert_eq!(finished.outcome.unwrap().unwrap().message_id, "final");

        page.messages[2].running_tool = true;
        page.messages[2].activity = 4.0;
        let running = observe(&page);
        assert!(!running.terminal_turn);
        assert!(running.outcome.unwrap().is_none());
        assert_eq!(running.activity.as_deref(), Some("4"));

        assert!(!opencode_observation(Ok(page.clone()), Some("another_turn"), None).terminal_turn);

        page.messages[2].running_tool = false;
        let failed_message = &mut page.messages[0];
        failed_message.phase = None;
        failed_message.completed = Some(5.0);
        failed_message.error =
            Some(json!({"status":401,"message":"provider rejected the request"}));
        let failed = observe(&page);
        assert!(failed.terminal_turn);
        assert!(failed.outcome.is_err());
    }

    #[test]
    fn callback_turn_uses_the_enrolled_user_message_id() {
        let mut messages = vec![
            message("assistant", "assistant", "failed", 2.0, None),
            message("enrolled-user", "user", "work", 1.0, None),
            message("queued-user", "user", "next", 3.0, None),
            message("queued-tool", "assistant", "working", 4.0, None),
        ];
        messages[0].completed = Some(2.0);
        messages[0].error = Some(json!({
            "type": "unrecognized_provider",
            "message":"provider rejected the request"
        }));
        messages[0].parent_id = Some("enrolled-user".into());
        messages[3].parent_id = Some("queued-user".into());
        messages[3].running_tool = true;

        let turn = opencode_native_turn(&messages, false, Some("enrolled-user")).unwrap();
        assert_eq!(turn.turn_id, "enrolled-user");
        assert_eq!(
            turn.status,
            herder::application::scoped_stop::NativeTurnStatus::Failed
        );
        assert_eq!(turn.last_assistant.as_deref(), Some("failed"));
        assert_eq!(
            turn.failure.as_deref(),
            Some("FAILED (unrecognized_provider): provider rejected the request")
        );
    }

    #[test]
    fn maps_read_failures_to_workflow_observations() {
        for (error, expected) in [
            (
                "OpenCode message history returned HTTP 404",
                WorkflowReadError::SessionMissing,
            ),
            ("transport timed out", WorkflowReadError::Timeout),
        ] {
            let observation = opencode_observation(Err(ReadError(error.into())), None, None);
            assert_eq!(observation.read_error, Some(expected));
            assert!(!observation.terminal_turn);
        }
    }

    #[test]
    fn workflow_error_keeps_http_status_for_retry_classification() {
        let mut failed = message("failed", "assistant", "", 2.0, None);
        failed.completed = Some(2.0);
        failed.error = Some(json!({"type":"provider.internal","status":503}));
        let observation = opencode_observation(
            Ok(OpenCodeSessionMessages {
                session_id: "ses_fixture".into(),
                previous: None,
                next: None,
                messages: vec![message("user", "user", "work", 1.0, None), failed],
            }),
            Some("user"),
            None,
        );

        assert!(observation.outcome.unwrap_err().contains("503"));
    }
}

fn bounded_status(
    needs_permission: bool,
    archived: bool,
    running: bool,
    outcome: Option<&str>,
) -> &'static str {
    if needs_permission {
        "needs_input"
    } else if archived {
        "stopped"
    } else if running {
        "running"
    } else if outcome
        .is_some_and(|value| matches!(value, "failed" | "error" | "cancelled" | "interrupted"))
    {
        "failed"
    } else {
        "idle"
    }
}

impl OwnerApp {
    async fn status(
        &self,
        identity: &ConnectionIdentity,
        session_ref: &str,
    ) -> rmcp::model::CallToolResult {
        use rmcp::model::CallToolResult;
        let (canonical, address, _) = match super::owner_reads::authorize_reference(
            identity,
            &self.policy,
            &self.instance,
            session_ref,
        ) {
            Ok(value) => value,
            Err(code) => {
                return CallToolResult::structured_error(json!({"code":code,"effect":"none"}));
            }
        };
        let callbacks = match super::owner_reads::read_store(&self.policy).and_then(|db| {
            herder::application::completion::outbox_for_child(&db, &canonical.0)
                .map_err(|_| "scope_unavailable")
        }) {
            Ok(callbacks) => callbacks,
            Err(code) => {
                return CallToolResult::structured_error(json!({"code":code,"effect":"none"}));
            }
        };
        let session = match self
            .reader
            .reader
            .get_session(&address, "herder-owner-status")
            .await
        {
            Ok(session) => session,
            Err(_) => {
                return CallToolResult::structured_error(
                    json!({"code":"source_unavailable","effect":"none"}),
                );
            }
        };
        let running = session.time.is_busy() == Some(true);
        let status = bounded_status(
            session.needs_permission == Some(true),
            session.time.archived.is_some(),
            running,
            session.outcome.as_deref(),
        );
        let recent = if running {
            None
        } else {
            match self
                .reader
                .reader
                .recent_messages(&address, "herder-owner-status-result")
                .await
            {
                Ok(recent) => Some(recent),
                Err(_) => {
                    return CallToolResult::structured_error(
                        json!({"code":"source_unavailable","effect":"none"}),
                    );
                }
            }
        };
        if !running {
            let after = match self
                .reader
                .reader
                .get_session(&address, "herder-owner-status-after-result")
                .await
            {
                Ok(session) => session,
                Err(_) => {
                    return CallToolResult::structured_error(
                        json!({"code":"source_unavailable","effect":"none"}),
                    );
                }
            };
            if after.time.updated != session.time.updated {
                return CallToolResult::structured(json!({
                    "session_ref": canonical.0,
                    "callbacks": callbacks,
                    "status": "running",
                    "complete": false,
                    "source": {"kind":"native-session-resource","bounded":true,"changedDuringRead":true}
                }));
            }
        }
        let assistant = recent
            .as_ref()
            .and_then(|messages| messages.assistant.as_ref());
        let (provider, model) = session
            .model
            .as_deref()
            .and_then(|model| model.split_once('/'))
            .unwrap_or(("", ""));
        let interface_quota =
            herder::application::interface_quota::snapshot(provider, model, None, None).await;
        CallToolResult::structured(json!({
            "session_ref": canonical.0,
            "callbacks": callbacks,
            "status": status,
            "native_session_id": address.native_session_id,
            "lastActivityAt": session.time.updated as i64,
            "finishedAt": assistant.and_then(|message| message.time.clone()),
            "assistant": assistant.map(|message| message.text.clone()),
            "failure": if status == "failed" { session.outcome.clone() } else { None },
            "model": session.model,
            "interfaceQuota": interface_quota,
            "complete": true,
            "source": {"kind":"native-session-resource","bounded":true,"messageReads":if running {0}else{2}}
        }))
    }

    async fn export(
        &self,
        identity: &ConnectionIdentity,
        session_ref: &str,
        format: &catalog::ExportFormat,
        options: &catalog::ExportOptions,
    ) -> Result<serde_json::Value, &'static str> {
        use serde_json::json;
        super::transcript_archive::validate(options)?;
        if options
            .host_id
            .as_deref()
            .is_some_and(|h| h != self.instance.node.0)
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
        let index_revision =
            super::owner_reads::observation_revision(identity, &self.policy, &canonical).ok();
        let reader = OpenCodeSessionReader::new(self.interrupt.control.connection().clone());
        let (bytes, session) = reader
            .raw_transcript(&address)
            .await
            .map_err(|_| "native_transcript_unavailable")?;
        let status = if session.needs_permission == Some(true) {
            "needs_input"
        } else if session.time.archived.is_some() {
            "stopped"
        } else {
            match session.time.is_busy() {
                Some(true) => "running",
                Some(false) => "idle",
                None => "unknown",
            }
        };
        let raw = json!({"lineage":super::owner_reads::export_lineage(identity,&self.policy,&canonical)?,"source":{"kind":"native-api","location":format!("/api/session/{}/message",address.native_session_id),"format":"json-pages"},"finishedAt":session.time.archived.map(|t|t as i64),"lastActivityAt":session.time.updated as i64,"timestampCoverage":"partial","complete":true});
        let mut projection = super::transcript_archive::Archive {
            workspace: &self.workspace,
            harness: "opencode",
            host: &self.instance.node.0,
            id: &address.native_session_id,
            session_ref: &canonical.0,
        }
        .save(&bytes, &raw, status, options)?;
        if !options.observation_only && let Some(expected) = &index_revision {
            super::owner_reads::observe_transcript_at(identity, &self.policy, &canonical, &bytes, true, expected);
        }
        if options.observation_only {
            let (provider, model) = session
                .model
                .as_deref()
                .and_then(|m| m.split_once('/'))
                .unwrap_or(("", ""));
            projection["model"] = json!(model);
            projection["interfaceQuota"] =
                herder::application::interface_quota::snapshot(provider, model, None, None).await;
        }
        Ok(projection)
    }
}

impl ApplicationPort for OwnerApp {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if let catalog::Request::HumanRequest(op) = request {
                return Some(
                    super::owner_opencode::human_request::call(
                        identity,
                        op,
                        &self.policy,
                        &self.authority,
                        SendMode::Queue,
                        self.deliver.as_ref(),
                        self.reader.as_ref(),
                    )
                    .await,
                );
            }
            if let catalog::Request::Session(catalog::Session::Status { session_ref }) = &request {
                return Some(self.status(identity, session_ref).await);
            }
            if let catalog::Request::Session(catalog::Session::Messages {
                session_ref,
                cursor: Some(cursor),
            }) = &request
                && cursor == "last_assistant"
            {
                let (canonical, address, _) = match super::owner_reads::authorize_reference(
                    identity,
                    &self.policy,
                    &self.instance,
                    session_ref,
                ) {
                    Ok(value) => value,
                    Err(code) => {
                        return Some(rmcp::model::CallToolResult::structured_error(
                            json!({"code":code,"effect":"none"}),
                        ));
                    }
                };
                return Some(
                    match self.reader.reader.latest_assistant_message(&address).await {
                        Ok(assistant) => {
                            if !matches!(
                                super::owner_reads::authorize_reference(identity, &self.policy, &self.instance, session_ref),
                                Ok((ref current, ref target, _)) if current == &canonical && target == &address
                            ) {
                                return Some(rmcp::model::CallToolResult::structured_error(
                                    json!({"code":"scope_unavailable","effect":"none"}),
                                ));
                            }
                            let messages: Vec<_> = assistant.into_iter().map(|message| json!({
                            "id":message.message_id,"role":"assistant","text":message.text,
                            "time":message.time,"partial":message.partial,"truncated":message.truncated
                        })).collect();
                            rmcp::model::CallToolResult::structured(json!({
                                "session_ref":canonical.0,
                                "page":{"messages":messages,"next_cursor":null,"complete":true}
                            }))
                        }
                        Err(_) => rmcp::model::CallToolResult::structured_error(
                            json!({"code":"source_unavailable","effect":"none"}),
                        ),
                    },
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
                            json!({"code":code,"effect":"none"}),
                        ));
                    }
                }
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
                        json!({"code":"unauthorized","effect":"none"}),
                    ));
                }
                return self.workflows.call_jobs(identity, request).await;
            }
            let request = match request {
                catalog::Request::Wait(catalog::Wait::Register {
                    session_ref,
                    request_key,
                    kind,
                    wake_message,
                }) => super::owner_launch::wait_registration_automation(
                    &session_ref,
                    &request_key,
                    &kind,
                    &wake_message,
                ),
                request => request,
            };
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
                let read = self.export(identity, session_ref, format, options).await;
                return Some(match read {
                    Ok(v) if v.get("code").is_some() => CallToolResult::structured_error(v),
                    Ok(v) => CallToolResult::structured(v),
                    Err(code) => CallToolResult::structured_error(
                        json!({"code":code,"host":self.instance.node.0}),
                    ),
                });
            }
            if let Some(result) = self.policy.discover_instance(identity, &request, None) {
                return Some(result);
            }
            if matches!(
                &request,
                catalog::Request::Session(catalog::Session::Context { .. })
            ) {
                return super::owner_reads::handle(
                    identity,
                    self.authority.caller_session(),
                    &request,
                    &self.policy,
                    &self.instance,
                    &self.workspace,
                    &|_, _| {
                        Err(ReadError(
                            "session context does not read the native adapter".into(),
                        ))
                    },
                );
            }
            if let Some(result) = super::owner_reads::native_search(
                identity,
                &request,
                &self.policy,
                &self.workspace,
                |address| {
                    let connection = self.interrupt.control.connection().clone();
                    std::thread::scope(|scope| {
                        scope
                            .spawn(move || {
                                let rt = tokio::runtime::Builder::new_current_thread()
                                    .enable_all()
                                    .build()
                                    .map_err(|e| {
                                        herder::domain::adapter::ReadError(e.to_string())
                                    })?;
                                rt.block_on(async {
                                    OpenCodeSessionReader::new(connection)
                                        .raw_transcript(address)
                                        .await
                                        .map(|(bytes, _)| (bytes, "json-pages"))
                                })
                            })
                            .join()
                            .map_err(|_| {
                                herder::domain::adapter::ReadError("transcript unavailable".into())
                            })?
                    })
                },
                |address| {
                    let connection = self.interrupt.control.connection().clone();
                    let address = address.clone();
                    let session = thread_block_on(async move {
                        OpenCodeSessionReader::new(connection)
                            .get_session(&address, "herder-search-metadata")
                            .await
                    })?;
                    Ok(
                        json!({"id":session.address.native_session_id,"title":session.title,"cwd":session.directory}),
                    )
                },
            ) {
                return Some(result);
            }
            if let Some(result) = super::owner_reads::native_opencode_registered_list(
                identity,
                self.authority.caller_session(),
                &request,
                &self.policy,
                OpenCodeSessionReader::new(self.interrupt.control.connection().clone()),
            )
            .await
            {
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
                    SendMode::Queue,
                    &self.waits,
                    self.deliver.as_ref(),
                )
                .await;
            }
            if let Some(result) = self.waits.call(identity, request.clone()).await {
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
            let session = match &request {
                catalog::Request::Session(catalog::Session::Messages { session_ref, .. })
                | catalog::Request::Stop(catalog::Stop::Stop { session_ref, .. }) => {
                    SessionRef(session_ref.clone())
                }
                _ => return None,
            };
            let Caller::Principal(principal) = identity.caller() else {
                return Some(rmcp::model::CallToolResult::structured_error(
                    json!({"code":"unauthorized","effect":"none"}),
                ));
            };
            let mut grants = self.grants.clone();
            for action in [Action::Read, Action::Write] {
                let grant = match action {
                    Action::Read => {
                        self.policy
                            .session_read_grant(&principal.id, &self.instance, &session)
                    }
                    Action::Write => {
                        self.policy
                            .session_write_grant(&principal.id, &self.instance, &session)
                    }
                    Action::Subscribe => Ok(None),
                };
                match grant {
                    Ok(Some(grant)) => grants.push(grant),
                    Ok(None) => {}
                    Err(_) => {
                        return Some(rmcp::model::CallToolResult::structured_error(
                            json!({"code":"policy_unavailable","effect":"none"}),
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
                catalog::Request::Session(_) => match authority() {
                    Ok(authority) => {
                        ScopedReadApplication::new(
                            authority,
                            self.instance.clone(),
                            grants,
                            MessageReader(self.messages.clone()),
                        )
                        .call(identity, request)
                        .await
                    }
                    Err(_) => None,
                },
                catalog::Request::Stop(_) => match authority() {
                    Ok(authority) => {
                        ScopedStopApplication::new_with_interrupt(
                            authority,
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

pub async fn build(
    opened: OpenedOwner,
    registry: Arc<DependencyRegistry>,
) -> Result<BoundOwner, Box<dyn std::error::Error>> {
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
        create: OpenCodeCreateControl::new(connection.clone()).with_profile_directory(profile.runtime_cwd.clone()),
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
    let native_exec = super::owner_launch::open_native_exec(
        opened.owner.native_exec.clone(),
        config.as_ref(),
        &policy,
        &authority,
        &identity,
    )?;
    let keys = config.map(|c| DeliveryKeyRegistry::new(c.resources)).transpose()?.map(Arc::new);
    let delivery = |port| -> Result<_, &'static str> {
        let app = ScopedDeliverApplication::new(authority.clone(), instance.clone(), grants.clone(),
            reader.clone(), port, "9999-12-31T23:59:59Z".into())
            .map_err(|_| "invalid OpenCode delivery policy")?
            .with_delivery_mode(SendMode::Queue).map_err(|_| "invalid OpenCode delivery mode")?
            .with_policy(policy.clone())
            .with_automatic_continuation(automatic_continuation && keys.is_some());
        Ok(Arc::new(match &keys { Some(k) => app.with_delivery_keys(k.clone()), None => app }))
    };
    let deliver = delivery(control.clone())?;
    let automatic = delivery(Arc::new(NativeControl { automation: true, ..(*control).clone() }))?;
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
    ));
    let profile = opened.owner.opencode_recovery;
    let handoff = profile.as_ref().and_then(|p| p.legacy_handoff.clone());
    let workflow_jobs = Arc::new(WorkflowApplication::open_jobs(&policy.db)?);
    let waits = Arc::new(
        WaitAutomationApplication::new(
            source.clone(),
            registry,
            automatic,
            catalog::DeliveryMode::Queue,
            reconciler.clone(),
            policy.clone(),
        )
        .with_workflow_jobs(Some(workflow_jobs.clone())).with_owner_watchdog(Arc::new(control.control.clone()))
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
        (&policy.db, workflow_jobs, false),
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
    workflows.start_tick();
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
    let _ = workflows.attach_reads(app.clone());
    let app = super::owner_coordination::mount(app, &instance.node.0, authority.caller_session());
    let server = ScopedTaskServer::new(identity.clone(), grants, authority, app)
        .with_request_limit(opened.owner.request_limit)
        .with_owner_label(instance.instance_id.clone())
        .with_saturated_stop_hold()
        .with_create_policy(policy.clone())
        .with_reconciler(reconciler);
    Ok(BoundOwner {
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
    })
}
pub async fn serve(opened: OpenedOwner) -> Result<(), Box<dyn std::error::Error>> {
    let registry = Arc::new(DependencyRegistry::new());
    let fallback = opened.clone();
    let binding = match build(opened, registry.clone()).await {
        Ok(binding) => binding,
        Err(error) => {
            let reason = error.to_string();
            eprintln!("owner adapter startup unavailable cause={reason}");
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
