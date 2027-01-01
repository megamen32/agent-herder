use super::*;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProcessRule {
    pub(super) version: u8,
    pub(super) rule_ref: String,
    pub(super) principal: String,
    pub(super) session_ref: String,
    pub(super) request_key: String,
    pub(super) execution_ref: String,
    pub(super) execution: catalog::ProcessExecution,
    pub(super) bindings: Vec<catalog::ProcessLeaseBinding>,
    pub(super) wake_message: String,
    /// Canonical local Start cwd observed in the immutable prepared record.
    /// Older rules omit it and retain the conservative legacy projection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) admitted_cwd: Option<std::path::PathBuf>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WaitState {
    pub(super) phase: String,
    pub(super) detail: Option<String>,
    pub(super) delivery_task: Option<String>,
    #[serde(default)]
    pub(super) wake_cancelled: bool,
    #[serde(default)]
    pub(super) cancel_generation: u64,
    #[serde(default)]
    pub(super) wake_message: Option<String>,
}
impl WaitState {
    pub(super) fn phase(phase: &str) -> Self {
        Self {
            phase: phase.into(),
            detail: None,
            delivery_task: None,
            wake_cancelled: false,
            cancel_generation: 0,
            wake_message: None,
        }
    }
    pub(super) fn settled(&self) -> bool {
        self.wake_cancelled
            || matches!(
                self.phase.as_str(),
                "ready" | "confirmed" | "cancelled" | "paused" | "rejected"
            )
    }
}
