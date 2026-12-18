use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingCall {
    pub key: String,
    pub kind: String,
    pub args: Value,
    #[serde(default)]
    pub issued_rev: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StepResult {
    Completed(Value),
    Failed(String),
    Suspended(Vec<PendingCall>),
}

pub type Journal = BTreeMap<String, JournalValue>;

pub(crate) const UNCONFIRMED_EXTERNAL_EFFECT: &str =
    "workflow_effect_unconfirmed: external call requires reconciliation after interrupted receipt";

pub(crate) struct ImmediateEffectClaim {
    pub(crate) inflight: Arc<Mutex<BTreeMap<String, String>>>,
    pub(crate) key: String,
}

impl Drop for ImmediateEffectClaim {
    fn drop(&mut self) {
        self.inflight.lock().expect("workflow dispatch state is not poisoned").remove(&self.key);
    }
}

pub(crate) enum ImmediateStart {
    Claimed(ImmediateEffectClaim),
    NotAdmitted,
    Reconcile,
}

pub(crate) fn last_report(events: &[Value]) -> Value {
    events
        .iter()
        .rev()
        .find(|event| event["kind"] == "report")
        .and_then(|event| event.get("value"))
        .cloned()
        .unwrap_or(Value::Null)
}
