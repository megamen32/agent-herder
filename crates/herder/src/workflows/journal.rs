use serde_json::Value;
use std::sync::Arc;
use workflows_core::exec_receipt::{ExecError, ExecJournal};
pub use workflows_core::journal::{
    Journal, JournalSettlement, JournalValue, sequence_journal,
    stamp_journal,
};

/// Host port: reads the bounded result of a saved execution receipt (an effect, so it lives here).
pub type ReplayLoader = Arc<dyn Fn(&ExecJournal) -> Result<Value, ExecError> + Send + Sync>;
