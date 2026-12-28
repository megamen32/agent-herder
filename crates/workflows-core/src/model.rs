//! Effect model shared by the replay reducer and its hosts.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One pending external effect requested by a workflow program.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingCall {
    pub key: String,
    pub kind: String,
    pub args: Value,
    #[serde(default)]
    pub issued_rev: u64,
}

/// Outcome of replaying a workflow program against its journal.
#[derive(Debug, Clone, PartialEq)]
pub enum StepResult {
    Completed(Value),
    Failed(String),
    Suspended(Vec<PendingCall>),
}
