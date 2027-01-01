//! Durable, cooperative background jobs for the native owner runtime.
//!
//! The registry is deliberately small. It persists ownership and terminal
//! evidence, turns an interrupted non-terminal job into `interrupted` on the
//! next open, and never replays work whose admission is ambiguous.

mod archive;
mod helpers;
pub mod listing;
mod mcp;
mod ops;
mod registry;
mod runs;
mod workflow_changes;
pub use workflow_changes::subscribe_workflow_changes;
mod store_cache;
mod types;

#[cfg(test)]
mod history_tests;
#[cfg(test)]
mod slow_disk_tests;
#[cfg(test)]
mod store_cache_tests;
#[cfg(test)]
mod tests;

pub(crate) use archive::{Listed, Newest, may_be_archived};
pub use listing::listed;
pub use registry::JobRegistry;
pub use types::{JobRecord, JobState};
pub(crate) use types::publication_unconfirmed;

/// Durable interruption epoch published with the regular workflow resume.
pub(crate) const WORKFLOW_OWNER_RECOVERY: &str = "workflow_owner_recovery_epoch";
