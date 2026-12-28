use super::*;

pub trait ParentSink {
    fn send(&self, item: &OutboxItem) -> Result<Option<Value>, ParentSinkError>;
}
#[derive(Debug)]
pub struct ParentSinkError {
    pub code: &'static str,
    pub retry_at: Option<u64>,
    /// The pause the bridge named for a cooldown refusal (`owner_read_cooling_down`, `rate_limited`), in ms.
    pub retry_after_ms: Option<u64>,
    pub message: String,
}
impl ParentSinkError {
    pub fn unknown(code: &'static str) -> Self {
        Self {
            code,
            retry_at: None,
            retry_after_ms: None,
            message: code.into(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OutboxItem {
    pub child: SessionRef,
    pub parent: SessionRef,
    pub event_id: String,
    pub request_key: String,
    pub payload: Value,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    Accepted,
    Duplicate,
    Conflict,
    Invalid,
    TooLarge,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Record {
    pub(super) item: OutboxItem,
    #[serde(default)]
    pub(super) created_at: Option<u64>,
    pub(super) attempts: u64,
    pub(super) ready_at: u64,
    pub(super) finished: bool,
    /// Last parent-occupancy observation; not a delivery receipt or attempt.
    #[serde(default, skip_serializing_if = "is_false")]
    pub(super) parent_busy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) bundle_key: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub(super) bundle_missing: bool,
    /// How often a stored send was proven never to have reached the parent.
    /// Each such answer is final under its key, so the next try needs a new one.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(super) resends: u64,
    #[serde(default)]
    pub(super) cloud_dispatch_unsettled: Option<bool>,
    pub(super) receipt: Option<Value>,
    #[serde(default)]
    pub(super) attempt_log: Vec<AttemptRecord>,
    /// Attempts dropped from `attempt_log` by a stale close. Absent when zero.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(super) attempt_log_truncated: u64,
}
fn is_false(value: &bool) -> bool {
    !*value
}
fn is_zero(value: &u64) -> bool {
    *value == 0
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct AttemptRecord {
    pub(super) attempt: u64,
    pub(super) started_at: u64,
    pub(super) finished_at: Option<u64>,
    pub(super) outcome: String,
    pub(super) error: Option<String>,
}
pub struct Lease {
    pub item: OutboxItem,
    pub(super) revision: u64,
    pub(super) record: Record,
}
pub struct CompletionCore<F> {
    pub(super) writer: Writer,
    pub(super) clock: F,
}
#[derive(Debug)]
pub enum OutboxError {
    StoreUnavailable,
    InvalidRecord,
    LeaseUnavailable,
}

pub(super) const SCOPE: &str = "completion-outbox-v1";
/// The stored send of this key ended before anything was written to the parent.
pub const STORED_SEND_REFUSED: &str = "stored_send_refused";
pub(super) const PARENT_BUSY: &str = "parent_busy";
pub(super) const PARENT_BUSY_RETRY_MS: u64 = 30_000;
pub(super) const LEGACY_CLOUD_LEASE_MS: u64 = 600_000;
/// The newest attempts kept on a row; older ones are dropped.
pub(super) const ATTEMPT_LOG_LIMIT: usize = 16;
