use super::*;

#[derive(Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QueueState {
    pub auto_drain: bool,
    pub base_revision: u64,
    pub pending_count: usize,
    pub oldest_queue_item_id: Option<String>,
    pub native_state: String,
    pub loaded: bool,
    pub capability: &'static str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Snapshot {
    pub(super) session_id: String,
    pub(super) revision: u64,
    pub(super) seq: u64,
    pub(super) log_epoch: String,
    pub(super) control: Control,
    pub(super) queue: Queue,
}
#[derive(Deserialize)]
pub(super) struct Control {
    pub(super) phase: String,
    #[serde(flatten)] pub(super) extra: Value,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Queue {
    pub(super) auto_drain: bool,
    pub(super) items: Vec<Item>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Item {
    pub(super) queue_item_id: String,
}

impl Snapshot {
    pub(super) fn state(&self) -> QueueState {
        QueueState {
            auto_drain: self.queue.auto_drain,
            base_revision: self.revision,
            pending_count: self.queue.items.len(),
            oldest_queue_item_id: self.queue.items.first().map(|i| i.queue_item_id.clone()),
            native_state: self.control.phase.clone(),
            loaded: true,
            capability: "setAutoDrain",
        }
    }
}

pub(super) fn number(v: &Value) -> Result<u64, Error> {
    v.as_u64()
        .filter(|n| *n <= MAX_SAFE)
        .ok_or(Error::ProtocolError)
}
pub(super) fn string(v: &Value) -> Result<&str, Error> {
    v.as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Error::ProtocolError)
}


#[derive(Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum QueueStatus {
    Accepted,
    StaleNoWrite,
    NotSubmitted,
}
#[derive(Debug, Serialize)]
pub struct QueueOutcome {
    pub status: QueueStatus,
    pub state: QueueState,
}
