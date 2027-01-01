//! Caller-visible outcomes for fresh create and first-prompt delivery.
use crate::{
    domain::{
        adapter::{BrowserSendDiagnostic, NativeReceipt},
        address::SessionRef,
    },
    error::Diagnostic,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CreatePromptOutcome {
    CreateUnknown,
    /// `reason` is the adapter's caller-facing reason. A repeated request reads it back from
    /// the durable rejection.
    CreateDefinitelyNotSent {
        reason: Option<String>,
    },
    CreatePending,
    CreateQueued,
    CreateQueueFailed {
        code: &'static str,
        effect: &'static str,
        reason: Option<serde_json::Value>,
    },
    Conflict,
    BindingQuestion {
        session: SessionRef,
        question: serde_json::Value,
    },
    /// Create succeeded; delivery may have happened or may be blocked.
    DeliveryUnknownOrBlocked {
        session: SessionRef,
    },
    DeliveryTurnFailed {
        session: SessionRef,
        diagnostic: serde_json::Value,
    },
    DeliveryBrowserOutcomeUnknown {
        session: SessionRef,
        diagnostic: BrowserSendDiagnostic,
    },
    DeliveryDefinitelyNotSent {
        session: SessionRef,
        reason: Option<String>,
    },
    DeliveryNotSent {
        session: SessionRef,
        diagnostic: Diagnostic,
    },
    StoppedBeforeHandoff {
        session: SessionRef,
    },
    Admitted {
        session: SessionRef,
        receipt: NativeReceipt,
        recovered: bool,
    },
}
