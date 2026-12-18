use super::*;

pub use workflows_core::model::{PendingCall, StepResult};

pub use super::journal::Journal;

pub(crate) use workflows_core::journal::UNCONFIRMED_EXTERNAL_EFFECT;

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
