//! Scoped HumanStop authority: one pinned gate shared by stop and handoff.
//! Never infer authority from a native snapshot or create a second registry.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
compile_error!("scoped HumanStop gate requires supported Unix inode semantics");

pub mod archive;
pub mod attribution;
pub mod automation;
pub mod automation_driver;
mod codex_cloud;
mod codex_cloud_accounts;
mod codex_cloud_provision;
pub mod create_prompt;
pub mod create_recovery;
pub mod create_task;
pub mod enroll;
pub mod mcp_create;
pub mod mcp_deliver;
pub mod mcp_read;
pub mod mcp_stop;
pub mod mcp_task;
pub mod mcp_task_server;
pub mod message_index;
pub mod migration_quarantine;
pub mod process_automation;
pub mod recovery_handoff;
mod recovery_omniroute;
pub mod registration;
mod list_read;
pub mod session_autopilot;
pub mod session_recovery;
pub mod task_grants;
pub mod task_reconcile;
pub mod wait_automation;
mod wait_sources;
#[path = "../adapters/zcode/control.rs"]
pub mod zcode_queue;
pub use wait_sources::{NativeTurn, NativeTurnStatus};

use crate::auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrivateResource};
use crate::domain::address::SessionRef;
use crate::{
    application::{
        reconcile::{
            DurableDispatch, ReceiptBinding, StoreReceipt, StoredReceipt, create_payload_binding,
            dispatch_payload_binding_with_sender, load_native_receipt,
            store_native_receipt_with_sender,
        },
        target_gate::{PinnedTargetGateGuard, acquire_pinned, acquire_pinned_wait},
    },
    domain::adapter::{Admission, DispatchPlan, RequestKey, SendPayload, SubmitError},
    store::Writer,
};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use std::{os::unix::fs::MetadataExt, path::PathBuf};

/// Synchronous and bounded native write+admission. Returning guarantees that
/// this call has no surviving delegated writer. A timeout/disconnect after a
/// possible write is UNKNOWN; no retry. Only trusted adapters may implement it.
pub trait BoundedNativeHandoff {
    /// Check a decision made outside the gate against its durable revision under the handoff lock.
    fn permits_claim_locked(&self, _writer: &Writer) -> Result<bool, GateError> {
        Ok(true)
    }

    fn recovery_ancestors(&self) -> &[crate::domain::recovery::RecoveryAncestor] {
        &[]
    }

    fn requires_clear_waits(&self) -> bool {
        false
    }

    /// Read the initialized instance's upload capability before reserving a
    /// delivery key or creating a session. This check performs no native I/O.
    fn supports_attachments(&self) -> bool {
        false
    }

    fn attachment_refusal_reason(&self) -> Option<&'static str> {
        (!self.supports_attachments()).then_some("adapter_does_not_support_attachments")
    }

    fn requires_attachment_caption(&self) -> bool {
        false
    }

    fn current_turn_settings(
        &self,
        _: &crate::domain::address::SessionAddress,
    ) -> Result<crate::domain::turn_settings::TurnSettings, SubmitError> {
        Err(SubmitError::DefinitelyNotSent {
            reason: "Codex settings unavailable".into(),
        })
    }
    fn codex_turn_settings(&self) -> bool {
        false
    }
    /// The adapter selects a model on every send (`browserFeatures.modelSwitch`),
    /// so a requested model alone is a valid per-turn setting.
    fn model_switch(&self) -> bool {
        false
    }

    /// The mode this adapter prefers when the caller did not name a supported
    /// one. Trusted composition, never an MCP argument.
    fn preferred_delivery_mode(&self) -> Option<crate::domain::adapter::SendMode> {
        None
    }

    fn check_attachment_support(&self, payload: SendPayload<'_>) -> Result<(), GateError> {
        if !settings_supported(payload.settings, self.codex_turn_settings(), self.model_switch()) {
            return Err(GateError::SettingsUnsupported);
        }
        if payload.attachments().is_empty() {
            return Ok(());
        }
        if let Some(reason) = self.attachment_refusal_reason() {
            return Err(GateError::AttachmentsUnsupported(reason));
        }
        if self.requires_attachment_caption()
            && !crate::domain::attachment::has_browser_caption(payload.text)
        {
            return Err(GateError::InvalidAttachments(
                "the provider requires nonempty text with attachments",
            ));
        }
        Ok(())
    }

    fn submit_bounded(
        &self,
        plan: DispatchPlan,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError>;

    fn submit_bounded_payload(
        &self,
        plan: DispatchPlan,
        payload: SendPayload<'_>,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        if !payload.attachments().is_empty() {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "attachments unsupported by native adapter".into(),
            });
        }
        self.submit_bounded(plan, payload.text, key)
    }
}

#[cfg(test)]
#[path = "scoped_stop/attachment_handoff_tests.rs"]
mod attachment_handoff_tests;

/// An exact, bounded interrupt for the known native turn. Failure, including a
/// timeout or lost reply, is UNKNOWN and never confirms cancellation.
pub trait BoundedNativeInterrupt {
    fn interrupt_exact(
        &self,
        target: &crate::domain::address::SessionAddress,
        native_turn_id: &str,
    ) -> InterruptAttempt;
}

#[derive(Debug, PartialEq, Eq)]
pub enum InterruptAttempt {
    Interrupted,
    DefinitelyNotSent,
    OutcomeUnknown,
}

impl BoundedNativeInterrupt for crate::adapters::codex::control::CodexControl {
    fn interrupt_exact(
        &self,
        target: &crate::domain::address::SessionAddress,
        native_turn_id: &str,
    ) -> InterruptAttempt {
        use crate::adapters::codex::control::InterruptOutcome;
        match crate::adapters::codex::control::CodexControl::interrupt_exact(
            self,
            target,
            native_turn_id,
        ) {
            InterruptOutcome::Interrupted => InterruptAttempt::Interrupted,
            InterruptOutcome::DefinitelyNotSent { .. } => InterruptAttempt::DefinitelyNotSent,
            InterruptOutcome::OutcomeUnknown { .. } => InterruptAttempt::OutcomeUnknown,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum InterruptDisposition {
    HeldBeforeHandoff,
    InterruptAcknowledged,
    InterruptNotSent,
    InterruptUnknown,
}

/// An owned binding selected from the authoritative delivery ledger for a
/// session stop. The stop request key is only an idempotency preference; the
/// native turn is identified by the stored receipt bound to its intent.
pub struct NativeInterruptBinding {
    pub intent_id: String,
    pub request_key: String,
    pub address: crate::domain::address::SessionAddress,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct CodexCreateOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub service_tier: Option<String>,
}

impl CodexCreateOptions {
    fn payload_hash(
        &self,
        instance: &crate::domain::address::InstanceRef,
        payload: SendPayload<'_>,
    ) -> String {
        let legacy = create_payload_binding(instance, payload);
        if *self == Self::default() {
            return legacy;
        }
        let encoded = serde_json::to_vec(&(legacy, self)).expect("serializable create options");
        crate::application::reconcile::binding_hash("create-v1:", &encoded)
    }
}

/// Only a trusted native adapter that can prove an isolated root creation may
/// implement this synchronous bounded seam. UNKNOWN must never be retried.
pub trait BoundedFreshRootCreate {
    /// Selected by the trusted adapter, never by an MCP request. Existing
    /// adapters retain Start; Queue must be explicitly supported by snapshot.
    fn initial_delivery_mode(&self) -> crate::domain::adapter::SendMode {
        crate::domain::adapter::SendMode::Start
    }
    fn instance(&self) -> &crate::domain::address::InstanceRef;
    fn create_root_with_options(
        &self,
        key: &str,
        specification: &str,
        options: &CodexCreateOptions,
    ) -> Result<crate::domain::address::SessionAddress, SubmitError> {
        if *options != CodexCreateOptions::default() {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "unsupported create options".into(),
            });
        }
        self.create_root_bounded(key, specification)
    }
    fn create_root_bounded(
        &self,
        request_key: &str,
        specification: &str,
    ) -> Result<crate::domain::address::SessionAddress, SubmitError>;
    /// Whether the instance catalog lists `model`. A harness without a catalog
    /// check accepts every id, as before.
    fn model_in_catalog(&self, _model: &str) -> Result<bool, String> {
        Ok(true)
    }
}
/// Generation is issued by trusted server composition, not an MCP argument.
pub trait ScopeGenerationIssuer {
    fn issue(&self) -> Result<String, ()>;
}

/// Codex takes every turn setting; a model-switching adapter takes a model alone.
fn settings_supported(
    settings: Option<&crate::domain::turn_settings::TurnSettings>,
    codex: bool,
    model_switch: bool,
) -> bool {
    use crate::domain::turn_settings::TurnSettings;
    match settings {
        None => true,
        Some(_) if codex => true,
        Some(s) => model_switch && s.model.is_some() && *s == TurnSettings { model: s.model.clone(), ..TurnSettings::default() },
    }
}

#[test]
fn only_a_model_reaches_a_model_switching_adapter() {
    use crate::domain::turn_settings::TurnSettings;
    let model = TurnSettings { model: Some("6.2 Sol Instant".into()), ..TurnSettings::default() };
    let effort = TurnSettings { reasoning_effort: Some("low".into()), ..model.clone() };
    for (settings, codex, switch, expected) in [
        (None, false, false, true),
        (Some(&effort), true, false, true),
        (Some(&model), false, true, true),
        (Some(&model), false, false, false),
        (Some(&effort), false, true, false),
        (Some(&TurnSettings::default()), false, true, false),
    ] {
        assert_eq!(settings_supported(settings, codex, switch), expected);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum GateError {
    Unavailable,
    Busy,
    Invalid,
    InvalidAttachments(&'static str),
    AttachmentsUnsupported(&'static str),
    SettingsUnsupported,
    IdempotencyConflict,
    Store,
}
#[derive(Debug, PartialEq, Eq)]
pub enum StopDisposition {
    HeldBeforeHandoff,
    InterruptOrReconcileRequired,
}

/// Both paths come only from trusted launcher configuration, never from MCP.
#[derive(Clone)]
pub struct ScopedAuthority {
    db: PathBuf,
    gate: PathBuf,
    generation: String,
    migration_epoch: Option<String>,
    /// Trusted parent/caller from the protected launcher. Attribution only.
    caller_session: Option<crate::mcp::catalog::DeliveryPeer>,
}
mod index_snapshot;
pub mod watchlist;
impl ScopedAuthority {
    pub fn new(db: PathBuf, gate: PathBuf, generation: String) -> Result<Self, GateError> {
        if !db.is_absolute()
            || !gate.is_absolute()
            || db.parent() != gate.parent()
            || generation.is_empty()
        {
            return Err(GateError::Invalid);
        }
        let migration_epoch = match std::env::var("AGENT_HERDER_MIGRATION_EPOCH") {
            Ok(value)
                if !value.is_empty()
                    && value.len() <= 128
                    && value.trim() == value
                    && !value.chars().any(char::is_control) =>
            {
                Some(value)
            }
            Err(std::env::VarError::NotPresent) => None,
            _ => return Err(GateError::Invalid),
        };
        Ok(Self {
            db,
            gate,
            generation,
            migration_epoch,
            caller_session: None,
        })
    }

    /// Trusted launcher-only parent session. MCP callers cannot set it.
    pub fn with_caller_session(
        mut self,
        caller: Option<crate::mcp::catalog::DeliveryPeer>,
    ) -> Self {
        self.caller_session = caller;
        self
    }

    pub fn caller_session(&self) -> Option<&crate::mcp::catalog::DeliveryPeer> {
        self.caller_session.as_ref()
    }
    /// The trusted launcher matched a new authority outside the sealed legacy roster.
    /// An existing quarantine, if present, is still read and enforced.
    pub fn without_required_migration_epoch(mut self) -> Self {
        self.migration_epoch = None;
        self
    }

    /// How long the first durable claim of an intent waits for a legitimately
    /// contended gate before the delivery is refused as `scope_busy`. A burst
    /// of parallel operations queues behind each other here.
    const ADMISSION_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
    /// How long the phases after the admission wait for the gate. The intent
    /// is already claimed, so the operation continues instead of failing.
    const CONTENTION_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
    fn lock(&self) -> Result<(PinnedTargetGateGuard, Writer), GateError> {
        self.lock_inner(false, |_| GateError::Unavailable)
    }
    fn lock_wait(&self) -> Result<(PinnedTargetGateGuard, Writer), GateError> {
        self.lock_inner(true, |_| GateError::Unavailable)
    }
    /// Wait a bounded time for the exclusive gate instead of failing at once.
    /// Concurrent operations on the same instance queue behind each other
    /// rather than reporting a false unknown outcome.
    pub fn lock_bounded(
        &self,
        wait: std::time::Duration,
    ) -> Result<(PinnedTargetGateGuard, Writer), GateError> {
        let deadline = std::time::Instant::now() + wait;
        loop {
            match self.lock() {
                Err(GateError::Busy) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                other => return other,
            }
        }
    }
    /// A read snapshot of the pinned authoritative store. It never takes the
    /// exclusive write gate, so one adapter inside a native handoff cannot make
    /// an unrelated session unreadable. The pinned gate and database identity
    /// are still verified exactly as for a write.
    pub fn read_snapshot(&self) -> Result<Writer, GateError> {
        let gm = std::fs::symlink_metadata(&self.gate).map_err(|_| GateError::Unavailable)?;
        let dm = std::fs::symlink_metadata(&self.db).map_err(|_| GateError::Unavailable)?;
        let db_parent = self.db.parent().and_then(|path| path.canonicalize().ok());
        let gate_parent = self.gate.parent().and_then(|path| path.canonicalize().ok());
        if !dm.is_file()
            || dm.nlink() != 1
            || dm.mode() & 0o077 != 0
            || dm.uid() != gm.uid()
            || db_parent.is_none()
            || db_parent != gate_parent
        {
            return Err(GateError::Unavailable);
        }
        let writer = Writer::open_read_only(&self.db).map_err(|_| GateError::Unavailable)?;
        let row: Option<(String,i64,i64,i64,i64)> = writer.connection().query_row("SELECT generation,gate_device,gate_inode,database_device,database_inode FROM humanstop_authority WHERE singleton=1", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(|_| GateError::Unavailable)?;
        let expected = (
            self.generation.clone(),
            i64::try_from(gm.dev()).map_err(|_| GateError::Unavailable)?,
            i64::try_from(gm.ino()).map_err(|_| GateError::Unavailable)?,
            i64::try_from(dm.dev()).map_err(|_| GateError::Unavailable)?,
            i64::try_from(dm.ino()).map_err(|_| GateError::Unavailable)?,
        );
        if row != Some(expected) {
            return Err(GateError::Unavailable);
        }
        Ok(writer)
    }
    fn lock_inner<E: From<GateError>>(
        &self,
        wait: bool,
        store_error: fn(rusqlite::Error) -> E,
    ) -> Result<(PinnedTargetGateGuard, Writer), E> {
        let gm = std::fs::symlink_metadata(&self.gate).map_err(|_| GateError::Unavailable)?;
        let acquire = if wait {
            acquire_pinned_wait
        } else {
            acquire_pinned
        };
        let guard = acquire(&self.gate, gm.dev(), gm.ino()).map_err(|e| {
            if e.kind() == std::io::ErrorKind::WouldBlock {
                GateError::Busy
            } else {
                GateError::Unavailable
            }
        })?;
        let dm = std::fs::symlink_metadata(&self.db).map_err(|_| GateError::Unavailable)?;
        let db_parent = self.db.parent().and_then(|path| path.canonicalize().ok());
        let gate_parent = self.gate.parent().and_then(|path| path.canonicalize().ok());
        if !dm.is_file()
            || dm.nlink() != 1
            || dm.mode() & 0o077 != 0
            || dm.uid() != gm.uid()
            || db_parent.is_none()
            || db_parent != gate_parent
        {
            return Err(GateError::Unavailable.into());
        }
        let writer = Writer::open_file(&self.db).map_err(store_error)?;
        let row: Option<(String,i64,i64,i64,i64)> = writer.connection().query_row("SELECT generation,gate_device,gate_inode,database_device,database_inode FROM humanstop_authority WHERE singleton=1", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(store_error)?;
        let expected = (
            self.generation.clone(),
            i64::try_from(gm.dev()).map_err(|_| GateError::Unavailable)?,
            i64::try_from(gm.ino()).map_err(|_| GateError::Unavailable)?,
            i64::try_from(dm.dev()).map_err(|_| GateError::Unavailable)?,
            i64::try_from(dm.ino()).map_err(|_| GateError::Unavailable)?,
        );
        if row != Some(expected) {
            return Err(GateError::Unavailable.into());
        }
        Ok((guard, writer))
    }
    /// Hold the same canonical gate from before native creation until the
    /// immutable mapping, all root scopes and scope generation commit together.
    pub fn create_fresh_root<
        C: BoundedFreshRootCreate,
        I: crate::application::target::SessionRefIssuer,
        G: ScopeGenerationIssuer,
    >(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        control: &C,
        issuer: &I,
        generations: &G,
        request: crate::application::target::CreateRequest<'_>,
    ) -> Result<crate::application::target::CreateResult, GateError> {
        self.create_bound_root(
            identity,
            grants,
            control,
            issuer,
            generations,
            &request.into_payload_request(),
            &CodexCreateOptions::default(),
        )
    }

    // Only the composite create path can introduce attachments, after checking
    // its exact delivery adapter. The native root operation receives text only.
    fn create_bound_root<
        C: BoundedFreshRootCreate,
        I: crate::application::target::SessionRefIssuer,
        G: ScopeGenerationIssuer,
    >(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        control: &C,
        issuer: &I,
        generations: &G,
        request: &crate::application::target::CreateRequest<'_, SendPayload<'_>>,
        options: &CodexCreateOptions,
    ) -> Result<crate::application::target::CreateResult, GateError> {
        use crate::{
            application::target::CreateResult,
            store::{intents::PrepareResult, lineage::NewCreateLineageIntent},
        };
        let instance = control.instance();
        let target = serde_json::to_string(instance).map_err(|_| GateError::Invalid)?;
        identity
            .authorize(
                grants,
                &PrivateResource::Resource(format!("instance:{target}")),
                Action::Write,
            )
            .map_err(|_| GateError::Invalid)?;
        let Caller::Principal(principal) = identity.caller() else {
            return Err(GateError::Invalid);
        };
        let specification = request.specification;
        if request.request_key.is_empty() || specification.is_empty() {
            return Err(GateError::Invalid);
        }
        let (gate, mut writer) = self.lock_bounded(Self::CONTENTION_WAIT)?;
        let held: bool = writer.connection().query_row("SELECT EXISTS(SELECT 1 FROM humanstop_holds WHERE scope_ref='global' AND released_at IS NULL) OR EXISTS(SELECT 1 FROM holds WHERE session_ref='global' AND released_at IS NULL)",[],|r|r.get(0)).map_err(|_|GateError::Store)?;
        if held {
            return Err(GateError::Invalid);
        }
        let payload = options.payload_hash(instance, specification);
        if create_recovery::queued_create_payload(
            writer.connection(),
            &principal.id,
            instance,
            request.request_key,
        )?
        .is_some_and(|bound| bound != payload)
        {
            return Err(GateError::IdempotencyConflict);
        }
        // Recovery of an existing exact request is observational. Quarantine
        // must prevent a fresh intent and native creation, never replay one.
        let existing: Option<String> = writer.connection().query_row(
            "SELECT payload_hash FROM intents WHERE principal=?1 AND target=?2 AND request_key=?3",
            params![principal.id.0, target, request.request_key], |r| r.get(0),
        ).optional().map_err(|_| GateError::Store)?;
        if let Some(existing) = existing {
            return if existing == payload {
                Ok(CreateResult::Existing)
            } else {
                Err(GateError::IdempotencyConflict)
            };
        }
        if migration_quarantine::check_locked(
            writer.connection(),
            &self.generation,
            self.migration_epoch.as_deref(),
            instance,
            None,
            Some(request.request_key),
        )?
        .blocked
        {
            return Err(GateError::Invalid);
        }
        let intent = NewCreateLineageIntent {
            intent_id: request.intent_id,
            task_id: request.task_id,
            creator_ref: &principal.id.0,
            target: &target,
            request_ref: request.request_key,
            payload_hash: &payload,
            now: request.now,
            retain_until: request.retain_until,
        };
        match writer
            .prepare_create_lineage_intent(&intent)
            .map_err(|_| GateError::Store)?
        {
            PrepareResult::Created { .. } => (),
            PrepareResult::Existing { .. } => return Ok(CreateResult::Existing),
            PrepareResult::Conflict { .. } => return Err(GateError::IdempotencyConflict),
        }
        let session = issuer.issue().map_err(|_| GateError::Unavailable)?;
        let generation = generations.issue().map_err(|_| GateError::Unavailable)?;
        if session.0.is_empty()
            || generation.is_empty()
            || session.0.len() > 4096
            || generation.len() > 4096
            || session.0.chars().any(char::is_control)
            || generation.chars().any(char::is_control)
        {
            return Err(GateError::Invalid);
        }
        use crate::application::target::SessionRegistry;
        if writer
            .resolve(&session)
            .map_err(|_| GateError::Unavailable)?
            .is_some()
            || writer
                .connection()
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM humanstop_sessions WHERE scope_generation=?1)",
                    [&generation],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(|_| GateError::Store)?
        {
            return Err(GateError::Invalid);
        }
        if !writer
            .claim_create_exact(&intent)
            .map_err(|_| GateError::Store)?
        {
            return Ok(CreateResult::Existing);
        }
        // The durable intent is claimed above. Release the canonical gate for
        // the native creation: a slow create must not serialize every other
        // session behind it, and a lost answer stays recoverable through the
        // claimed intent and its request key.
        drop(writer);
        drop(gate);
        let created =
            control.create_root_with_options(request.request_key, specification.text, options);
        // Re-acquire the gate to commit the mapping of the created session.
        let (gate, mut writer) = self.lock_bounded(Self::CONTENTION_WAIT)?;
        let address = match created {
            Err(SubmitError::DefinitelyNotSent { reason }) => {
                writer
                    .mark_create_rejected(&intent, &reason)
                    .map_err(|_| GateError::Store)?;
                return Ok(CreateResult::DefinitelyNotSent);
            }
            Ok(a)
                if a.instance == *instance
                    && !a.native_session_id.is_empty()
                    && a.native_session_id.len() <= 4096
                    && !a.native_session_id.chars().any(char::is_control) =>
            {
                a
            }
            _ => {
                writer
                    .mark_create_unknown(&intent)
                    .map_err(|_| GateError::Store)?;
                return Ok(CreateResult::Unknown);
            }
        };
        let receipt=serde_json::json!({"version":1,"request_key":request.request_key,"instance":address.instance,"native_session_id":address.native_session_id,"session_ref":session.0,"parent_ref":null}).to_string();
        match writer.commit_created_scoped_root(
            &gate,
            &intent,
            &session.0,
            &address,
            None,
            &generation,
            &receipt,
        ) {
            Ok(true) => Ok(CreateResult::Created(session)),
            _ => {
                writer
                    .mark_create_unknown(&intent)
                    .map_err(|_| GateError::Store)?;
                Ok(CreateResult::Unknown)
            }
        }
    }

    /// Resolve only fresh, scope-provisioned sessions through this authority.
    pub fn resolve_session(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &crate::domain::address::InstanceRef,
    ) -> Result<(crate::domain::address::SessionAddress, String), GateError> {
        self.resolve_session_for_action(identity, grants, session, instance, Action::Write)
    }

    /// Read authorization is independent of write authorization and still
    /// requires a verified scoped binding in the authoritative store.
    pub fn resolve_session_read(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &crate::domain::address::InstanceRef,
    ) -> Result<(crate::domain::address::SessionAddress, String), GateError> {
        self.resolve_session_for_action(identity, grants, session, instance, Action::Read)
    }

    /// Read the authoritative HumanStop state for one exact authorized session.
    /// Native status is intentionally irrelevant: only the pinned store's
    /// global, inherited and session scopes determine `held`.
    pub fn human_stop_held(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &crate::domain::address::InstanceRef,
    ) -> Result<bool, GateError> {
        identity
            .authorize(grants, &PrivateResource::Session(session.clone()), Action::Read)
            .map_err(|_| GateError::Invalid)?;
        self.list_read()?.human_stop_held(identity, grants, session, instance)
    }

    fn resolve_session_for_action(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &crate::domain::address::InstanceRef,
        action: Action,
    ) -> Result<(crate::domain::address::SessionAddress, String), GateError> {
        identity
            .authorize(grants, &PrivateResource::Session(session.clone()), action)
            .map_err(|_| GateError::Invalid)?;
        // Resolving a binding is a read. It never contends with the exclusive
        // write gate, so a slow adapter in a native handoff cannot make an
        // unrelated session unreadable. The mutation rechecks under the gate.
        let writer = self.read_snapshot()?;
        use crate::application::target::SessionRegistry;
        let address = writer
            .resolve(session)
            .map_err(|_| GateError::Unavailable)?
            .ok_or(GateError::Invalid)?;
        if &address.instance != instance {
            return Err(GateError::Invalid);
        }
        let scope: Option<String> = writer.connection().query_row("SELECT scope_generation FROM humanstop_sessions WHERE session_ref=?1 AND authority_generation=?2", params![session.0,self.generation], |r|r.get(0)).optional().map_err(|_|GateError::Store)?;
        Ok((address, scope.ok_or(GateError::Invalid)?))
    }
    /// Atomically prepare an intent only after exact scoped identity and hold
    /// checks. The subsequent claim and handoff each independently recheck.
    pub fn prepare(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        b: &ReceiptBinding<'_>,
        scope_generation: &str,
        plan: &DispatchPlan,
        message: &str,
        task_id: &str,
        now: &str,
        retain_until: &str,
    ) -> Result<Option<String>, GateError> {
        self.prepare_with_sender(
            identity,
            grants,
            b,
            scope_generation,
            plan,
            message,
            task_id,
            now,
            retain_until,
            None,
        )
    }
    pub fn prepare_with_sender<'a>(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        b: &ReceiptBinding<'_>,
        scope_generation: &str,
        plan: &DispatchPlan,
        message: impl Into<SendPayload<'a>>,
        task_id: &str,
        now: &str,
        retain_until: &str,
        sender: Option<&crate::mcp::catalog::DeliveryPeer>,
    ) -> Result<Option<String>, GateError> {
        use crate::store::intents::{NewIntent, PrepareResult};
        authorize_session(identity, grants, b)?;
        let (_gate, mut writer) = self.lock_bounded(Self::ADMISSION_WAIT)?;
        if plan.target != *b.address
            || !scope_allowed(writer.connection(), b, scope_generation, &self.generation)?
        {
            return Ok(None);
        }
        let payload = dispatch_payload_binding_with_sender(plan, message, sender);
        match writer
            .prepare_intent(&NewIntent {
                intent_id: b.intent_id,
                task_id,
                principal: b.principal,
                target: b.target_ref,
                request_key: b.request_key,
                payload_hash: &payload,
                now,
                retain_until,
            })
            .map_err(|_| GateError::Store)?
        {
            PrepareResult::Created { intent_id, .. }
            | PrepareResult::Existing { intent_id, .. } => Ok(Some(intent_id)),
            PrepareResult::Conflict { .. } => Err(GateError::Invalid),
        }
    }
    /// Claim and stop are serialized by SQLite; handoff takes the OS gate and
    /// rechecks every scope again after claim. The target comes from Writer.
    pub fn claim(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        b: &ReceiptBinding<'_>,
        generation: &str,
        plan: &DispatchPlan,
        message: &str,
        now: &str,
    ) -> Result<bool, GateError> {
        self.claim_with_sender(identity, grants, b, generation, plan, message, now, None)
    }
    pub fn claim_with_sender<'a>(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        b: &ReceiptBinding<'_>,
        generation: &str,
        plan: &DispatchPlan,
        message: impl Into<SendPayload<'a>>,
        now: &str,
        sender: Option<&crate::mcp::catalog::DeliveryPeer>,
    ) -> Result<bool, GateError> {
        authorize_session(identity, grants, b)?;
        let (_gate, mut writer) = self.lock_bounded(Self::CONTENTION_WAIT)?;
        let tx = writer
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| GateError::Store)?;
        if !scope_allowed(&tx, b, generation, &self.generation)? || plan.target != *b.address {
            return Ok(false);
        }
        let n = tx.execute("UPDATE intents SET state='dispatching',updated_at=?6 WHERE intent_id=?1 AND principal=?2 AND target=?3 AND request_key=?4 AND payload_hash=?5 AND state='prepared' AND native_receipt IS NULL", params![b.intent_id,b.principal,b.target_ref,b.request_key,dispatch_payload_binding_with_sender(plan,message,sender),now]).map_err(|_|GateError::Store)?;
        if n == 1 {
            tx.execute("INSERT INTO humanstop_dispatches(intent_id,scope_generation,phase,updated_at) VALUES (?1,?2,'claimed',?3)",params![b.intent_id,generation,now]).map_err(|_|GateError::Store)?;
        }
        tx.commit().map_err(|_| GateError::Store)?;
        Ok(n == 1)
    }
    /// Caller must already hold exact session-write ACL. No SQLite transaction
    /// remains open during the bounded native operation; the gate remains held.
    pub fn handoff<C: BoundedNativeHandoff>(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        b: &ReceiptBinding<'_>,
        generation: &str,
        plan: DispatchPlan,
        message: &str,
        now: &str,
        control: &C,
    ) -> Result<DurableDispatch, GateError> {
        self.handoff_with_sender(
            identity, grants, b, generation, plan, message, now, None, control,
        )
    }
    pub fn handoff_with_sender<'a, C: BoundedNativeHandoff>(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        b: &ReceiptBinding<'_>,
        generation: &str,
        plan: DispatchPlan,
        message: impl Into<SendPayload<'a>>,
        now: &str,
        sender: Option<&crate::mcp::catalog::DeliveryPeer>,
        control: &C,
    ) -> Result<DurableDispatch, GateError> {
        let message = message.into();
        authorize_session(identity, grants, b)?;
        let (_gate, mut writer) = self.lock_bounded(Self::CONTENTION_WAIT)?;
        let pending_wait = (control.requires_clear_waits()
            || mcp_stop::stall::registered(writer.connection(), b.principal, b.target_ref, b.request_key)?)
            && !wait_automation::WaitAutomationApplication::blocking_rules_locked(
                &writer, b.principal, b.target_ref, &b.address.instance,
            ).map_err(|_| GateError::Store)?.is_empty();
        let ancestor_held =
            self.recovery_ancestors_held(&writer, b, control.recovery_ancestors())?;
        let claim_current = control.permits_claim_locked(&writer)?;
        {
            let tx = writer
                .connection_mut()
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| GateError::Store)?;
            let valid_intent: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM intents WHERE intent_id=?1 AND principal=?2 AND target=?3 AND request_key=?4 AND payload_hash=?5 AND state='dispatching' AND native_receipt IS NULL)", params![b.intent_id,b.principal,b.target_ref,b.request_key,dispatch_payload_binding_with_sender(&plan,message,sender)], |r|r.get(0)).map_err(|_|GateError::Store)?;
            if !valid_intent || plan.target != *b.address {
                return Ok(DurableDispatch::NotClaimed);
            }
            let claimed: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM humanstop_dispatches WHERE intent_id=?1 AND scope_generation=?2 AND phase='claimed')",params![b.intent_id,generation],|r|r.get(0)).map_err(|_|GateError::Store)?;
            if !claimed {
                return Ok(DurableDispatch::NotClaimed);
            }
            if !scope_identity_valid(&tx, b, generation, &self.generation)? {
                tx.execute("UPDATE intents SET state='unknown',updated_at=?2 WHERE intent_id=?1 AND state='dispatching'", params![b.intent_id,now]).map_err(|_|GateError::Store)?;
                tx.commit().map_err(|_| GateError::Store)?;
                return Ok(DurableDispatch::Unknown);
            }
            let mut migration = self.migration_for_address(&tx, b.address, b.request_key)?;
            // Derived wake/create keys never erase the original reserved key.
            // Resolve trusted lineage from this same authority transaction.
            if !migration.blocked {
                let origins = [
                    process_automation::migration_origin_key(
                        &tx,
                        b.principal,
                        b.target_ref,
                        b.request_key,
                    )?,
                    wait_automation::migration_origin_key(
                        &tx,
                        b.principal,
                        b.target_ref,
                        b.request_key,
                        b.address,
                    )?,
                    create_prompt::migration_origin_key(&tx, b)?,
                ];
                for key in origins.into_iter().flatten() {
                    let decision = self.migration_for_address(&tx, b.address, &key)?;
                    if decision.blocked {
                        migration = decision;
                        break;
                    }
                }
            }
            if migration.blocked {
                tx.execute("UPDATE intents SET state='rejected',updated_at=?2 WHERE intent_id=?1 AND state='dispatching'", params![b.intent_id,now]).map_err(|_|GateError::Store)?;
                tx.execute("UPDATE humanstop_dispatches SET phase='stopped',updated_at=?2 WHERE intent_id=?1 AND phase='claimed'",params![b.intent_id,now]).map_err(|_|GateError::Store)?;
                let result = serde_json::json!({"outcome":"migration_quarantined","native_submit":"definitely_not_sent","reason":migration.reason,"record_refs":migration.record_refs}).to_string();
                tx.execute("UPDATE tasks SET result_json=?2,updated_at=?3 WHERE task_id=(SELECT task_id FROM intents WHERE intent_id=?1)", params![b.intent_id,result,now]).map_err(|_|GateError::Store)?;
                tx.commit().map_err(|_| GateError::Store)?;
                return Ok(DurableDispatch::StoppedBeforeHandoff);
            }
            if !claim_current || pending_wait || ancestor_held || scope_held(&tx, b)? {
                tx.execute("UPDATE intents SET state='rejected',updated_at=?2 WHERE intent_id=?1 AND state='dispatching'", params![b.intent_id,now]).map_err(|_|GateError::Store)?;
                tx.execute("UPDATE humanstop_dispatches SET phase='stopped',updated_at=?2 WHERE intent_id=?1 AND phase='claimed'",params![b.intent_id,now]).map_err(|_|GateError::Store)?;
                let result = if !claim_current {
                    r#"{"outcome":"rejected","native_submit":"definitely_not_sent","reason":"semantic decision changed before handoff"}"#
                } else if pending_wait {
                    r#"{"outcome":"waiting_before_handoff","native_submit":"definitely_not_sent"}"#
                } else {
                    r#"{"outcome":"stopped_before_handoff","native_submit":"definitely_not_sent"}"#
                };
                tx.execute("UPDATE tasks SET result_json=?2,updated_at=?3 WHERE task_id=(SELECT task_id FROM intents WHERE intent_id=?1)", params![b.intent_id,result,now]).map_err(|_|GateError::Store)?;
                tx.commit().map_err(|_| GateError::Store)?;
                return Ok(DurableDispatch::StoppedBeforeHandoff);
            }
            if scope_unsettled(&tx, b)? {
                tx.execute("UPDATE intents SET state='unknown',updated_at=?2 WHERE intent_id=?1 AND state='dispatching'", params![b.intent_id,now]).map_err(|_|GateError::Store)?;
                tx.commit().map_err(|_| GateError::Store)?;
                return Ok(DurableDispatch::Unknown);
            }
            let begun = tx.execute("UPDATE humanstop_dispatches SET phase='handing_off',updated_at=?2 WHERE intent_id=?1 AND phase='claimed'",params![b.intent_id,now]).map_err(|_|GateError::Store)?;
            if begun != 1 {
                return Ok(DurableDispatch::NotClaimed);
            }
            tx.commit().map_err(|_| GateError::Store)?;
        }
        let effective_mode = plan.mode;
        // The durable 'handing_off' row is committed above. Release the
        // canonical gate for the bounded native call: an unrelated session is
        // no longer serialized behind this adapter, and a stop arriving during
        // the call still sees the in-flight intent and demands reconciliation.
        let codex = control.codex_turn_settings();
        drop(writer);
        drop(_gate);
        let (decision, outcome) = if codex {
            match codex_settings::decide(control, &plan.target, message) {
                Ok(decision) => {
                    let mut payload = message;
                    payload.decision = Some(&decision.settings);
                    let outcome = control.submit_bounded_payload(
                        plan,
                        payload,
                        &RequestKey(b.request_key.into()),
                    );
                    (Some(decision), outcome)
                }
                Err(error) => (None, Err(error)),
            }
        } else {
            (
                None,
                control.submit_bounded_payload(plan, message, &RequestKey(b.request_key.into())),
            )
        };
        // Re-acquire the gate to record the outcome durably. The intent state
        // guards below make a concurrent stop authoritative.
        let (_gate, mut writer) = self.lock_bounded(Self::CONTENTION_WAIT)?;
        if let Some(decision) = &decision {
            codex_settings::save_decision(&writer, b, decision, now)?;
        }
        codex_settings::record_delivery_mode(&writer, b.intent_id, effective_mode, now)?;
        if let Err(SubmitError::DefinitelyNotSent { reason }) = &outcome {
            let diagnostic = serde_json::json!({"outcome": "rejected", "native_submit": "definitely_not_sent", "reason": reason}).to_string();
            let tx = writer
                .connection_mut()
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| GateError::Store)?;
            let intent = tx.execute("UPDATE intents SET state='rejected',updated_at=?2 WHERE intent_id=?1 AND state='dispatching' AND native_receipt IS NULL", params![b.intent_id,now]).map_err(|_| GateError::Store)?;
            let phase = tx.execute("UPDATE humanstop_dispatches SET phase='finished',updated_at=?2 WHERE intent_id=?1 AND phase='handing_off'", params![b.intent_id,now]).map_err(|_| GateError::Store)?;
            let task = tx.execute("UPDATE tasks SET result_json=?2,updated_at=?3 WHERE task_id=(SELECT task_id FROM intents WHERE intent_id=?1)",params![b.intent_id,diagnostic,now]).map_err(|_| GateError::Store)?;
            if (intent, phase, task) != (1, 1, 1) {
                return Err(GateError::Store);
            }
            tx.commit().map_err(|_| GateError::Store)?;
            return Ok(DurableDispatch::DefinitelyNotSent(
                crate::error::safe_refusal_reason(reason),
            ));
        }
        if let Err(SubmitError::BrowserOutcomeUnknown(diagnostic)) = &outcome {
            let raw = serde_json::json!({"browser_diagnostic": diagnostic}).to_string();
            let tx = writer
                .connection_mut()
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| GateError::Store)?;
            let intent = tx.execute("UPDATE intents SET state='unknown',updated_at=?2 WHERE intent_id=?1 AND state='dispatching' AND native_receipt IS NULL", params![b.intent_id,now]).map_err(|_| GateError::Store)?;
            let phase = tx.execute("UPDATE humanstop_dispatches SET phase='finished',updated_at=?2 WHERE intent_id=?1 AND phase='handing_off'",params![b.intent_id,now]).map_err(|_| GateError::Store)?;
            let task = tx.execute("UPDATE tasks SET result_json=?2,updated_at=?3 WHERE task_id=(SELECT task_id FROM intents WHERE intent_id=?1) AND status<>'completed'",params![b.intent_id,raw,now]).map_err(|_| GateError::Store)?;
            if (intent, phase, task) != (1, 1, 1) {
                return Err(GateError::Store);
            }
            tx.commit().map_err(|_| GateError::Store)?;
            return Ok(DurableDispatch::BrowserOutcomeUnknown(*diagnostic));
        }
        let (receipt, warning) = match outcome {
            Ok(admission) if admission.receipt.target == *b.address && !admission.receipt.native_id.is_empty() =>
                (Some(admission.receipt), admission.warning),
            _ => (None, None),
        };
        if let Some(receipt) = receipt {
            let stored =
                store_native_receipt_with_sender(writer.connection_mut(), b, &receipt, now, sender)
                    .map_err(|_| GateError::Store)?;
            if matches!(stored, StoreReceipt::Stored | StoreReceipt::AlreadyStored) {
                let n=writer.connection().execute("UPDATE intents SET state='admitted',updated_at=?2 WHERE intent_id=?1 AND state='dispatching' AND native_receipt IS NOT NULL", params![b.intent_id,now]).map_err(|_|GateError::Store)?;
                if n == 1 {
                    writer.connection().execute("UPDATE humanstop_dispatches SET phase='finished',updated_at=?2 WHERE intent_id=?1 AND phase='handing_off'",params![b.intent_id,now]).map_err(|_|GateError::Store)?;
                    if let Some(warning) = warning {
                        let _ = writer.connection().execute("UPDATE tasks SET result_json=?2 WHERE task_id=(SELECT task_id FROM intents WHERE intent_id=?1) AND status<>'completed'",params![b.intent_id,serde_json::json!({"native_warning":warning}).to_string()]);
                    }
                    return Ok(DurableDispatch::Admitted(receipt));
                }
            }
        }
        writer.connection().execute("UPDATE intents SET state='unknown',updated_at=?2 WHERE intent_id=?1 AND state='dispatching'", params![b.intent_id,now]).map_err(|_|GateError::Store)?;
        writer.connection().execute("UPDATE humanstop_dispatches SET phase='finished',updated_at=?2 WHERE intent_id=?1 AND phase='handing_off'",params![b.intent_id,now]).map_err(|_|GateError::Store)?;
        Ok(DurableDispatch::Unknown)
    }
    /// Stops any registered scope, including global or ancestor scopes. A stop
    /// after a possible handoff needs an exact native interrupt or reconciliation.
    pub fn stop(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        scope: &str,
        reason: &str,
        now: &str,
    ) -> Result<StopDisposition, GateError> {
        let resource = if scope == "global" {
            PrivateResource::Resource("humanstop:global".into())
        } else if let Some(reference) = scope.strip_prefix("session:") {
            if reference.is_empty() {
                return Err(GateError::Invalid);
            }
            PrivateResource::Session(SessionRef(reference.into()))
        } else {
            PrivateResource::Resource(format!("humanstop:scope:{scope}"))
        };
        identity
            .authorize(grants, &resource, Action::Write)
            .map_err(|_| GateError::Invalid)?;
        let (_gate, mut writer) = self.lock_wait()?;
        let tx = writer
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| GateError::Store)?;
        let valid: bool = tx
            .query_row(
                "SELECT ?1='global' OR EXISTS(SELECT 1 FROM humanstop_scopes WHERE scope_ref=?1)",
                [scope],
                |r| r.get(0),
            )
            .map_err(|_| GateError::Store)?;
        if !valid || reason.is_empty() || now.is_empty() {
            return Err(GateError::Invalid);
        }
        tx.execute("INSERT INTO humanstop_holds(scope_ref,reason,created_at,released_at) VALUES (?1,?2,?3,NULL) ON CONFLICT(scope_ref) DO UPDATE SET reason=excluded.reason,created_at=excluded.created_at,released_at=NULL",params![scope,reason,now]).map_err(|_|GateError::Store)?;
        process_automation::cancel_for_stop(&tx, scope, now)?;
        wait_automation::cancel_for_stop(&tx, scope, now)?;
        let possible: bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM intents i JOIN humanstop_scopes s ON s.session_ref=i.target WHERE s.scope_ref=?1 AND i.state IN ('dispatching','admitted','unknown','confirmed'))", [scope], |r|r.get(0)).map_err(|_|GateError::Store)?;
        tx.commit().map_err(|_| GateError::Store)?;
        Ok(if possible {
            StopDisposition::InterruptOrReconcileRequired
        } else {
            StopDisposition::HeldBeforeHandoff
        })
    }
    /// Session-specific stop followed by an exact interrupt only when the
    /// authoritative store has the original bound native receipt. A missing
    /// receipt or lost interrupt reply is UNKNOWN and never a resend signal.
    pub fn stop_session_and_interrupt<C: BoundedNativeInterrupt>(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        b: &ReceiptBinding<'_>,
        reason: &str,
        now: &str,
        control: &C,
    ) -> Result<InterruptDisposition, GateError> {
        authorize_session(identity, grants, b)?;
        let scope = format!("session:{}", b.target_ref);
        {
            let (_guard, writer) = self.lock_wait()?;
            if let crate::application::reconcile::StoredReceipt::Found(receipt) = writer
                .load_native_receipt(b)
                .map_err(|_| GateError::Store)?
            {
                let existing: Option<(String, String)> = writer
                    .connection()
                    .query_row(
                        "SELECT native_turn_id,state FROM humanstop_interrupts WHERE intent_id=?1 OR (session_ref=?2 AND native_turn_id=?3)",
                        params![b.intent_id,b.target_ref,receipt.native_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(|_| GateError::Store)?;
                if let Some((turn, state)) = existing {
                    return Ok(match (turn == receipt.native_id, state.as_str()) {
                        (true, "acknowledged") => InterruptDisposition::InterruptAcknowledged,
                        (true, "not_sent") => InterruptDisposition::InterruptNotSent,
                        _ => InterruptDisposition::InterruptUnknown,
                    });
                }
            }
        }
        let status = self.stop(identity, grants, &scope, reason, now)?;
        if status == StopDisposition::HeldBeforeHandoff {
            return Ok(InterruptDisposition::HeldBeforeHandoff);
        }
        let (_guard, mut writer) = self.lock_wait()?;
        let receipt = match writer
            .load_native_receipt(b)
            .map_err(|_| GateError::Store)?
        {
            crate::application::reconcile::StoredReceipt::Found(receipt) => receipt,
            crate::application::reconcile::StoredReceipt::Unknown => {
                return Ok(InterruptDisposition::InterruptUnknown);
            }
        };
        let tx = writer
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| GateError::Store)?;
        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT native_turn_id,state FROM humanstop_interrupts WHERE intent_id=?1 OR (session_ref=?2 AND native_turn_id=?3)",
                params![b.intent_id,b.target_ref,receipt.native_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|_| GateError::Store)?;
        if let Some((turn, state)) = existing {
            return Ok(match (turn == receipt.native_id, state.as_str()) {
                (true, "acknowledged") => InterruptDisposition::InterruptAcknowledged,
                (true, "not_sent") => InterruptDisposition::InterruptNotSent,
                _ => InterruptDisposition::InterruptUnknown,
            });
        }
        tx.execute("INSERT INTO humanstop_interrupts(intent_id,session_ref,native_turn_id,state,updated_at) VALUES (?1,?2,?3,'dispatching',?4)",params![b.intent_id,b.target_ref,receipt.native_id,now]).map_err(|_|GateError::Store)?;
        tx.commit().map_err(|_| GateError::Store)?;
        // The hold and the unique interrupt intent are durable before native IO.
        // There is no transaction during the bounded wait; the gate stays held.
        let (state, disposition) = match control
            .interrupt_exact(&receipt.target, &receipt.native_id)
        {
            InterruptAttempt::Interrupted => {
                ("acknowledged", InterruptDisposition::InterruptAcknowledged)
            }
            InterruptAttempt::DefinitelyNotSent => {
                ("not_sent", InterruptDisposition::InterruptNotSent)
            }
            InterruptAttempt::OutcomeUnknown => ("unknown", InterruptDisposition::InterruptUnknown),
        };
        writer.connection().execute("UPDATE humanstop_interrupts SET state=?2,updated_at=?3 WHERE intent_id=?1 AND state='dispatching'",params![b.intent_id,state,now]).map_err(|_|GateError::Store)?;
        Ok(disposition)
    }
    /// Find the exact durable native receipt to interrupt for one session.
    /// Prefer a matching request key when a caller supplies one, then use the
    /// newest stored receipt. Invalid or missing receipts are skipped and never
    /// become permission to send a new native command.
    pub fn find_native_interrupt_binding(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &crate::domain::address::InstanceRef,
        preferred_request_key: &str,
        require_exact: bool,
    ) -> Result<Option<NativeInterruptBinding>, GateError> {
        let (address, _) = self.resolve_session_read(identity, grants, session, instance)?;
        let (_gate, writer) = self.lock()?;
        let principal = match identity.caller() {
            Caller::Principal(principal) => principal.id.0.clone(),
            _ => return Err(GateError::Invalid),
        };
        let mut statement = writer
            .connection()
            .prepare(
                "SELECT intent_id,request_key FROM intents WHERE principal=?1 AND target=?2 AND native_receipt IS NOT NULL AND state IN ('dispatching','admitted','unknown','confirmed') AND (?4=0 OR request_key=?3) ORDER BY CASE WHEN request_key=?3 THEN 0 ELSE 1 END, updated_at DESC, intent_id DESC",
            )
            .map_err(|_| GateError::Store)?;
        let rows = statement
            .query_map(
                params![principal, session.0, preferred_request_key, require_exact],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .map_err(|_| GateError::Store)?;
        for row in rows {
            let (intent_id, request_key) = row.map_err(|_| GateError::Store)?;
            let binding = ReceiptBinding {
                intent_id: &intent_id,
                principal: &principal,
                target_ref: &session.0,
                request_key: &request_key,
                address: &address,
            };
            if let StoredReceipt::Found(receipt) =
                load_native_receipt(writer.connection(), &binding).map_err(|_| GateError::Store)?
            {
                return Ok(Some(NativeInterruptBinding {
                    intent_id,
                    request_key,
                    address: receipt.target,
                }));
            }
        }
        Ok(None)
    }
}
fn authorize_session(
    identity: &ConnectionIdentity,
    grants: &[Grant],
    b: &ReceiptBinding<'_>,
) -> Result<(), GateError> {
    if !matches!(identity.caller(), Caller::Principal(p) if p.id.0 == b.principal) {
        return Err(GateError::Invalid);
    }
    identity
        .authorize(
            grants,
            &PrivateResource::Session(SessionRef(b.target_ref.into())),
            Action::Write,
        )
        .map_err(|_| GateError::Invalid)
}
fn scope_allowed(
    c: &rusqlite::Connection,
    b: &ReceiptBinding<'_>,
    scope_generation: &str,
    authority_generation: &str,
) -> Result<bool, GateError> {
    Ok(
        scope_identity_valid(c, b, scope_generation, authority_generation)?
            && !scope_held(c, b)?
            && !scope_unsettled(c, b)?,
    )
}
fn scope_unsettled(c: &rusqlite::Connection, b: &ReceiptBinding<'_>) -> Result<bool, GateError> {
    c.query_row("SELECT EXISTS(SELECT 1 FROM intents i LEFT JOIN humanstop_dispatches d ON d.intent_id=i.intent_id WHERE i.target=?1 AND (i.state='unknown' OR d.phase='handing_off' OR (d.phase='claimed' AND i.intent_id<>?2)))",params![b.target_ref,b.intent_id],|r|r.get(0)).map_err(|_|GateError::Store)
}
fn scope_identity_valid(
    c: &rusqlite::Connection,
    b: &ReceiptBinding<'_>,
    scope_generation: &str,
    authority_generation: &str,
) -> Result<bool, GateError> {
    c.query_row("SELECT EXISTS(SELECT 1 FROM humanstop_sessions s JOIN session_bindings b ON b.session_ref=s.session_ref WHERE s.session_ref=?1 AND s.authority_generation=?2 AND s.scope_generation=?3 AND b.node_ref=?4 AND b.instance_id=?5 AND b.native_session_id=?6 AND EXISTS(SELECT 1 FROM humanstop_scopes WHERE session_ref=s.session_ref AND scope_ref='global') AND EXISTS(SELECT 1 FROM humanstop_scopes WHERE session_ref=s.session_ref AND scope_ref='session:'||s.session_ref))",params![b.target_ref,authority_generation,scope_generation,b.address.instance.node.0,b.address.instance.instance_id,b.address.native_session_id],|r|r.get(0)).map_err(|_|GateError::Store)
}
fn scope_held(c: &rusqlite::Connection, b: &ReceiptBinding<'_>) -> Result<bool, GateError> {
    if process_automation::wake_cancelled(c, b.principal, b.target_ref, b.request_key)? {
        return Ok(true);
    }
    if wait_automation::wake_cancelled(c, b.principal, b.target_ref, b.request_key)? {
        return Ok(true);
    }
    c.query_row("SELECT EXISTS(SELECT 1 FROM humanstop_scopes s JOIN humanstop_holds h ON h.scope_ref=s.scope_ref WHERE s.session_ref=?1 AND h.released_at IS NULL) OR EXISTS(SELECT 1 FROM holds h WHERE h.released_at IS NULL AND (h.session_ref=?1 OR h.session_ref IN (SELECT scope_ref FROM humanstop_scopes WHERE session_ref=?1)))",[b.target_ref],|r|r.get(0)).map_err(|_|GateError::Store)
}
mod codex_settings;
