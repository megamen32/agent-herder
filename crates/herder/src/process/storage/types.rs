use super::*;

#[derive(Debug, Clone)]
pub struct ExecutionStore {
    pub(crate) root: PathBuf,
    pub(crate) node_ref: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoreMetadata {
    pub(crate) schema_version: u32,
    pub(crate) node_ref: String,
}

/// Conservative capacity references in the existing store, under store.lock.
/// Records and completion receipts remain the authority for every outcome.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ActiveReservations {
    pub(crate) version: u32,
    pub(crate) executions: BTreeSet<String>,
}
