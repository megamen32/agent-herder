use super::*;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WaitRule {
    pub(super) version: u8,
    pub(super) rule_ref: String,
    pub(super) principal: String,
    pub(super) session_ref: String,
    pub(super) request_key: String,
    pub(super) rule: catalog::AutomationRule,
    pub(super) created_at: String,
    pub(super) due_unix_ms: Option<u64>,
    /// Baseline observation captured once at admission for external sources.
    pub(super) baseline: Option<Value>,
    pub(super) target: SessionProof,
    pub(super) dependencies: Vec<SessionProof>,
    #[serde(default)]
    pub(super) next_dependencies: BTreeSet<String>,
}
impl WaitRule {
    pub(super) fn kind(&self) -> &'static str {
        match self.rule {
            catalog::AutomationRule::Timer { .. } => "timer",
            catalog::AutomationRule::SessionCompletion { .. } => "session_completion",
            catalog::AutomationRule::FileObservation { .. } => "file",
            catalog::AutomationRule::UrlObservation { .. } => "url",
            catalog::AutomationRule::WorkflowRunCompletion { .. } => "workflow_run",
            catalog::AutomationRule::CronSchedule { .. } => "cron",
            catalog::AutomationRule::WebhookEvent { .. } => "webhook",
            _ => "invalid",
        }
    }
    pub(super) fn message(&self) -> &str {
        match &self.rule {
            catalog::AutomationRule::Timer { wake_message, .. }
            | catalog::AutomationRule::SessionCompletion { wake_message, .. }
            | catalog::AutomationRule::FileObservation { wake_message, .. }
            | catalog::AutomationRule::UrlObservation { wake_message, .. }
            | catalog::AutomationRule::WorkflowRunCompletion { wake_message, .. }
            | catalog::AutomationRule::CronSchedule { wake_message, .. }
            | catalog::AutomationRule::WebhookEvent { wake_message, .. } => wake_message,
            _ => "",
        }
    }
    pub(super) fn all_proofs(&self) -> impl Iterator<Item = &SessionProof> {
        std::iter::once(&self.target).chain(&self.dependencies)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WaitState {
    pub(super) phase: String,
    pub(super) detail: Option<String>,
    pub(super) delivery_task: Option<String>,
    pub(super) wake_cancelled: bool,
    pub(super) cancel_generation: u64,
    pub(super) wake_message: Option<String>,
    pub(super) completed_dependencies: BTreeMap<String, NativeTurn>,
    #[serde(default)]
    pub(super) selected_turns: BTreeMap<String, NativeTurn>,
    pub(super) completed_at: Option<String>,
    pub(super) webhook_token: Option<String>,
}
impl WaitState {
    pub(super) fn new(rule: &WaitRule) -> Self {
        Self {
            phase: "armed".into(),
            detail: None,
            delivery_task: None,
            wake_cancelled: false,
            cancel_generation: 0,
            wake_message: None,
            completed_at: None,
            webhook_token: None,
            selected_turns: BTreeMap::new(),
            // A terminal turn at registration is the baseline for the next
            // turn, not proof that this wait has already fired. An explicitly
            // bound turn keeps its own path: it is joined exactly.
            completed_dependencies: rule
                .dependencies
                .iter()
                .filter(|p| !rule.next_dependencies.contains(&p.session_ref))
                .filter_map(|p| {
                    p.native_turn
                        .as_ref()
                        .filter(|t| t.status.terminal())
                        .map(|t| (p.session_ref.clone(), t.clone()))
                })
                .collect(),
        }
    }
    pub(super) fn settled(&self) -> bool {
        self.wake_cancelled
            || matches!(
                self.phase.as_str(),
                "confirmed" | "rejected" | "failed" | "paused" | "cancelled"
            )
    }
}
