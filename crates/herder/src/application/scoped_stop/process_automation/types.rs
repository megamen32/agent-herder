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
}

/// Local Start proof stored beside (not inside) the immutable legacy rule.
/// Previous binaries ignore this key and continue decoding identical rules.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CwdBinding {
    pub(super) version: u8,
    pub(super) rule_ref: String,
    pub(super) execution_ref: String,
    pub(super) rule_hash: String,
    pub(super) payload_hash: String,
    pub(super) cwd: std::path::PathBuf,
}

impl CwdBinding {
    pub(super) fn rule_hash(raw: &str) -> String {
        hex(&Sha256::digest(raw.as_bytes()))
    }

    pub(super) fn matches(
        &self,
        rule: &ProcessRule,
        raw: &str,
        record: &process::ExecutionRecord,
    ) -> bool {
        self.version == 1
            && self.rule_ref == rule.rule_ref
            && self.execution_ref == rule.execution_ref
            && self.rule_hash == Self::rule_hash(raw)
            && self.payload_hash == record.payload_hash
            && matches!(&record.request, process::ExecutionRequest::Start(spec) if self.cwd == spec.cwd)
    }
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
