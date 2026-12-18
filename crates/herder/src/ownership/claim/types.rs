use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerRecord {
    pub schema: String,
    pub storage_id: StorageId,
    pub scope: ResourceScope,
    pub claim: ResourceClaim,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimOutcome {
    Acquired,
    AlreadyOwned,
    Busy,
}

/// Durable occupancy evidence. A dead watcher does not prove its children
/// stopped. Only the execution adapter may resolve this binding after reading
/// a durable terminal receipt for the exact execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionBinding {
    pub resource_ref: ResourceRef,
    pub claim_id: String,
    pub principal_ref: String,
    pub resource_revision: u64,
    pub execution_ref: String,
    pub resolved_receipt: Option<String>,
}
