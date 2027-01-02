//! Public authority traits, outcome enums and bounded-native binding types.
use super::*;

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
    /// The adapter selects a model on every send, so a requested model alone is a valid setting.
    fn model_switch(&self) -> bool {
        false
    }

    /// A model-only request may be admitted without model switching.
    fn accepts_model_request(&self) -> bool { self.model_switch() }

    /// Where this session works, as far as the adapter can tell.
    fn session_place(&self, _: &crate::domain::address::SessionAddress) -> SessionPlace {
        SessionPlace::default()
    }

    /// The mode this adapter prefers when the caller did not name a supported
    /// one. Trusted composition, never an MCP argument.
    fn preferred_delivery_mode(&self) -> Option<crate::domain::adapter::SendMode> {
        None
    }

    fn check_attachment_support(&self, payload: SendPayload<'_>) -> Result<(), GateError> {
        let accepts_model = self.accepts_model_request();
        if !turn_settings_gate::settings_supported(
            payload.settings,
            self.codex_turn_settings(),
            accepts_model,
        ) {
            return Err(GateError::SettingsUnsupported(turn_settings_gate::refusal(
                payload.settings, accepts_model,
            )));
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

/// An exact, bounded interrupt for the known native turn. Failure, including a
/// timeout or lost reply, is UNKNOWN and never confirms cancellation.
pub trait BoundedNativeInterrupt {
    /// An explicitly advertised session-wide stop, independent of any previous
    /// delivery receipt. Never use it to interrupt a specific automated input.
    fn supports_session_stop(&self) -> bool {
        false
    }

    fn stop_native_session(&self, _target: &crate::domain::address::SessionAddress) -> NativeSessionStop {
        NativeSessionStop {
            background_commands: BackgroundCommands::Unconfirmed,
            native_interrupt: "required_or_reconcile",
        }
    }

    fn interrupt_exact(
        &self,
        target: &crate::domain::address::SessionAddress,
        native_turn_id: &str,
    ) -> InterruptAttempt;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundCommands {
    NoneRunning,
    StillRunning,
    Unconfirmed,
    Unsupported,
}

#[derive(Debug, serde::Serialize)]
pub struct NativeSessionStop {
    pub background_commands: BackgroundCommands,
    pub native_interrupt: &'static str,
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
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub service_tier: Option<String>,
}

impl CodexCreateOptions {
    pub(super) fn payload_hash(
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
    /// The trusted workspace actually used when a request omits its folder.
    fn default_create_folder(&self) -> Option<String> { None }
    /// Exact model IDs this instance can bind at creation. Empty when the
    /// capability is absent or its catalog cannot be read.
    fn account_create_models(&self) -> Vec<String> { Vec::new() }
    fn supports_child_create(&self) -> bool { false }
    /// Where a session that gets a child works.
    fn parent_place(&self, _: &crate::domain::address::SessionAddress) -> SessionPlace {
        SessionPlace::default()
    }
    fn create_child(&self, _parent: &str, _key: &str, _prompt: &str) -> Result<crate::domain::adapter::NativeReceipt, SubmitError> {
        Err(SubmitError::DefinitelyNotSent { reason: "Adapter does not support creation inside a session".into() })
    }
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

#[derive(Debug, PartialEq, Eq)]
pub enum GateError {
    Unavailable,
    Busy,
    Invalid,
    InvalidAttachments(&'static str),
    AttachmentsUnsupported(&'static str),
    SettingsUnsupported(serde_json::Value),
    IdempotencyConflict,
    Store,
}
#[derive(Debug, PartialEq, Eq)]
pub enum StopDisposition {
    HeldBeforeHandoff,
    InterruptOrReconcileRequired,
}
