//! Pure dispatch decisions and the boundary to a native session connection.
//!
//! A decision is based on a snapshot, not a lock: the application must recheck
//! the hold at admission and the native connection must enforce expected_turn.
use super::address::{Authorization, Availability, Capability, SessionAddress, Support};
use super::attachment::{InlineAttachment, validate_attachments};
use serde::Serialize;
use sha2::{Digest, Sha256};

/// Syntax of an adapter identifier in trusted runtime settings. Being a valid
/// identifier does not configure, install or authorize that adapter.
pub fn valid_harness_id(id: &str) -> bool {
    id.len() <= 128
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

#[test]
fn configured_harness_ids_are_names_not_paths_or_flags() {
    for (id, valid) in [("fixture-adapter.v2", true), ("", false), ("-flag", false), ("foreign/runner", false)] {
        assert_eq!(valid_harness_id(id), valid, "{id}");
    }
}

/// Transient native send input. Only the content binding crosses into the ledger.
#[derive(Clone, Copy)]
pub struct SendPayload<'a> {
    pub text: &'a str,
    attachments: &'a [InlineAttachment],
    attachments_sha256: Option<[u8; 32]>,
    pub settings: Option<&'a super::turn_settings::TurnSettings>,
    pub(crate) decision: Option<&'a super::turn_settings::TurnSettings>,
}

impl<'a> From<&'a str> for SendPayload<'a> {
    fn from(text: &'a str) -> Self {
        Self {
            text,
            attachments: &[],
            attachments_sha256: None,
            settings: None,
            decision: None,
        }
    }
}

impl<'a> From<&'a String> for SendPayload<'a> {
    fn from(text: &'a String) -> Self {
        text.as_str().into()
    }
}

impl<'a> SendPayload<'a> {
    pub fn new(text: &'a str, attachments: &'a [InlineAttachment]) -> Result<Self, &'static str> {
        if attachments.is_empty() {
            return Ok(text.into());
        }
        validate_attachments(attachments)?;
        // Base64 is canonical after validation. Prefix each field with its byte
        // length so file order and field boundaries survive hashing.
        let mut digest = Sha256::new();
        for file in attachments {
            for field in [&file.name, &file.mime_type, &file.data_base64] {
                digest.update((field.len() as u64).to_be_bytes());
                digest.update(field.as_bytes());
            }
        }
        Ok(Self {
            text,
            attachments,
            attachments_sha256: Some(digest.finalize().into()),
            settings: None,
            decision: None,
        })
    }

    pub fn with_settings(
        mut self,
        settings: Option<&'a super::turn_settings::TurnSettings>,
    ) -> Self {
        self.settings = settings;
        self
    }
    pub fn decided(self) -> Option<&'a super::turn_settings::TurnSettings> {
        self.decision
    }

    pub fn attachments(self) -> &'a [InlineAttachment] {
        self.attachments
    }

    pub fn is_empty(self) -> bool {
        self.text.is_empty() && self.attachments.is_empty()
    }

    /// A plain request retains its historical JSON string representation. A
    /// multipart request binds a distinct JSON shape that no string can encode.
    pub(crate) fn binding(self) -> impl Serialize + 'a {
        #[derive(Serialize)]
        #[serde(untagged)]
        enum Binding<'a> {
            WithSettings {
                text: &'a str,
                settings: &'a super::turn_settings::TurnSettings,
                attachments_sha256: Option<[u8; 32]>,
            },
            Text(&'a str),
            WithAttachments {
                text: &'a str,
                attachments_sha256: [u8; 32],
            },
        }
        if let Some(settings) = self.settings {
            return Binding::WithSettings {
                text: self.text,
                settings,
                attachments_sha256: self.attachments_sha256,
            };
        }
        match self.attachments_sha256 {
            Some(attachments_sha256) => Binding::WithAttachments {
                text: self.text,
                attachments_sha256,
            },
            None => Binding::Text(self.text),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterKind {
    Codex,
    OpenCode,
    ZCode,
    ChatGpt,
    Zai,
}

/// Static registry of concrete per-instance connections; no base adapter or plugin framework.
pub enum NativeAdapter<Codex, OpenCode, ZCode, ChatGpt, Zai> {
    Codex(Codex),
    OpenCode(OpenCode),
    ZCode(ZCode),
    ChatGpt(ChatGpt),
    Zai(Zai),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendMode {
    Current,
    Queue,
    Start,
}

impl SendMode {
    pub fn capability_name(self) -> &'static str {
        match self {
            Self::Current => "deliver.current",
            Self::Queue => "deliver.queue",
            Self::Start => "deliver.start",
        }
    }
    /// The wire name of this mode, as reported in an operation receipt.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Queue => "queue",
            Self::Start => "start",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionActivity {
    Idle,
    /// Exact persisted empty/terminal proof permits controlled Queue preparation.
    /// This is not an observation of a resident idle runtime.
    ColdPreparable,
    Busy {
        turn_id: String,
    },
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub address: SessionAddress,
    pub human_stop: bool,
    pub activity: SessionActivity,
    pub capabilities: Vec<Capability>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendCommand {
    pub mode: SendMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchPlan {
    pub target: SessionAddress,
    pub mode: SendMode,
    pub expected_turn: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionError {
    Stopped,
    UnsupportedMode(SendMode),
    SupportUnknown(SendMode),
    Unavailable,
    AvailabilityUnknown,
    Denied,
    AuthorizationUnknown,
    ActivityUnknown,
    ModeRequiresBusy,
    ModeRequiresIdle,
    MissingTurnId,
}

/// Select exactly the requested mode; never downgrade or create a session.
pub fn decide_send(
    snapshot: &SessionSnapshot,
    command: &SendCommand,
) -> Result<DispatchPlan, DecisionError> {
    if snapshot.human_stop {
        return Err(DecisionError::Stopped);
    }
    let capability = snapshot
        .capabilities
        .iter()
        .find(|c| c.name == command.mode.capability_name())
        .ok_or(DecisionError::SupportUnknown(command.mode))?;
    match capability.supported {
        Support::Unsupported => return Err(DecisionError::UnsupportedMode(command.mode)),
        Support::Unknown => return Err(DecisionError::SupportUnknown(command.mode)),
        Support::Supported => {}
    }
    match capability.available {
        Availability::Unavailable => return Err(DecisionError::Unavailable),
        Availability::Unknown => return Err(DecisionError::AvailabilityUnknown),
        Availability::Available => {}
    }
    match capability.authorized {
        Authorization::Denied => return Err(DecisionError::Denied),
        Authorization::Unknown => return Err(DecisionError::AuthorizationUnknown),
        Authorization::Authorized => {}
    }
    let expected_turn = match (&snapshot.activity, command.mode) {
        (SessionActivity::Unknown, _) => return Err(DecisionError::ActivityUnknown),
        (SessionActivity::ColdPreparable, SendMode::Queue) => None,
        (SessionActivity::ColdPreparable, SendMode::Start) => {
            return Err(DecisionError::ModeRequiresIdle);
        }
        (SessionActivity::ColdPreparable, SendMode::Current) => {
            return Err(DecisionError::ModeRequiresBusy);
        }
        (SessionActivity::Idle, SendMode::Current) => return Err(DecisionError::ModeRequiresBusy),
        (SessionActivity::Busy { .. }, SendMode::Start) => {
            return Err(DecisionError::ModeRequiresIdle);
        }
        // The adapter's own queue hands the input over once the target is
        // idle. It binds to no turn, so a later replay of the same key keeps
        // the same hash.
        (SessionActivity::Busy { .. }, SendMode::Queue) => None,
        (SessionActivity::Busy { turn_id }, _) if turn_id.is_empty() => {
            return Err(DecisionError::MissingTurnId);
        }
        (SessionActivity::Busy { turn_id }, _) => Some(turn_id.clone()),
        (SessionActivity::Idle, _) => None,
    };
    Ok(DispatchPlan {
        target: snapshot.address.clone(),
        mode: command.mode,
        expected_turn,
    })
}

#[path = "adapter_relax.rs"]
mod relax;
pub use relax::{recheck_send, relax_unknown};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestKey(pub String);

#[path = "adapter_admission.rs"]
mod admission;
pub use admission::{Admission, NativeReceipt};
pub(crate) use admission::foreign_draft_warning;

/// Reviewed browser failure context. It describes where observation stopped,
/// never whether a native submission may be repeated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct BrowserSendDiagnostic {
    stage: &'static str,
    reason: &'static str,
}

impl BrowserSendDiagnostic {
    pub(crate) fn from_pair(stage: &str, reason: &str) -> Option<Self> {
        let (stage, reasons): (&'static str, &[&'static str]) = match stage {
            "userio_preclick" => (
                "userio_preclick",
                &[
                    "storage_preflight",
                    "scope_list",
                    "tab_create",
                    "route",
                    "route_mismatch",
                    "route_timeout",
                    "admission_record",
                ],
            ),
            "before_click" => ("before_click", &["script_outcome_unknown"]),
            "wait_route" => (
                "wait_route",
                &[
                    "route_not_ready",
                    "transient_route",
                    "invalid_url",
                    "wrong_origin",
                    "wrong_native",
                    "exception",
                ],
            ),
            "read_snapshot" => (
                "read_snapshot",
                &[
                    "multiple_matches",
                    "message_not_found",
                    "snapshot_unverified",
                    "message_not_fresh",
                    "exception",
                ],
            ),
            "recheck_route" => (
                "recheck_route",
                &["invalid_url", "wrong_native", "exception"],
            ),
            _ => return None,
        };
        let reason = *reasons.iter().find(|&&known| known == reason)?;
        Some(Self { stage, reason })
    }

    pub(crate) fn belongs_to(self, harness: &str) -> bool {
        let caps = crate::adapters::ahap_dispatch::manifest::caps(harness);
        if self.stage == "userio_preclick" { caps.preclick_diagnostics } else { caps.send_diagnostics }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitError {
    /// The connection can prove that no native submission occurred.
    DefinitelyNotSent { reason: String },
    /// Submission may have happened; reconcile rather than sending again.
    OutcomeUnknown {
        receipt: Option<NativeReceipt>,
        reason: String,
    },
    /// Native input admitted; its turn failed. Never resubmit.
    TurnFailed { receipt: Option<NativeReceipt>, reason: String },
    /// A trusted browser runner supplied a reviewed diagnostic, not an admission receipt.
    BrowserOutcomeUnknown(BrowserSendDiagnostic),
    /// The same submission failure with a correlated ancillary warning.
    WithWarning { source: Box<SubmitError>, warning: SubmitWarning },
}

/// Warning contents may include a rescued draft. Never print them in diagnostics.
#[derive(Clone, PartialEq, Eq)]
pub struct SubmitWarning(serde_json::Value);
impl std::fmt::Debug for SubmitWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SubmitWarning(..)")
    }
}
impl SubmitError {
    pub(crate) fn with_warning(self, warning: Option<serde_json::Value>) -> Self {
        match warning {
            Some(warning) => Self::WithWarning { source: Box::new(self), warning: SubmitWarning(warning) },
            None => self,
        }
    }

    pub(crate) fn into_warning(self) -> (Self, Option<serde_json::Value>) {
        match self {
            Self::WithWarning { source, warning } => (*source, Some(warning.0)),
            error => (error, None),
        }
    }
}

#[test]
fn submit_warning_keeps_the_error_and_never_appears_in_debug() {
    let source = SubmitError::DefinitelyNotSent { reason: "fixture denial".into() };
    let warning = serde_json::json!({"code":"chatgpt_foreign_draft_restore_failed","text":"synthetic private draft"});
    let wrapped = source.clone().with_warning(Some(warning.clone()));
    assert!(!format!("{wrapped:?}").contains("synthetic private draft"));
    assert_eq!(wrapped.into_warning(), (source.clone(), Some(warning)));
    assert_eq!(source.clone().with_warning(None).into_warning(), (source, None));
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observation {
    Confirmed { receipt: NativeReceipt },
    Rejected { receipt: NativeReceipt },
    Pending { receipt: NativeReceipt },
    Unknown { receipt: NativeReceipt },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadError(pub String);
/// Read-only adapters need not implement control operations.
#[allow(async_fn_in_trait)]
pub trait NativeSessionReader {
    async fn snapshot(&self, target: &SessionAddress) -> Result<SessionSnapshot, ReadError>;
    async fn reconcile(&self, receipt: &NativeReceipt) -> Result<Observation, ReadError>;
    fn chatgpt_binding(&self, _target:&SessionAddress, _input:&str, _confirm:Option<&str>) -> Option<serde_json::Value> { None }
    async fn reconcile_admitted_recovery(
        &self,
        receipt: &NativeReceipt,
        _request_key: &str,
    ) -> Result<Observation, ReadError> {
        self.reconcile(receipt).await
    }
    /// Recover only a native admission already bound to this exact session and
    /// original request key. Implementations must perform bounded reads only;
    /// caller IDs, text similarity and turn IDs are not native message evidence.
    /// Absence or ambiguity never permits a new submission.
    async fn recover_admission(
        &self,
        _target: &SessionAddress,
        _key: &RequestKey,
    ) -> Result<Option<NativeReceipt>, ReadError> {
        Ok(None)
    }
}

#[allow(async_fn_in_trait)]
pub trait NativeSessionControl {
    async fn submit(
        &self,
        plan: DispatchPlan,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError>;
}

#[cfg(test)]
#[path = "adapter_tests.rs"]
mod tests;
