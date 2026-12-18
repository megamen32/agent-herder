//! Advisory FIFO leases. The two JSONL files are authoritative; readers never
//! need a database or the daemon. All times are Unix seconds.

mod apply;
mod liveness;
mod queue;
mod storage;
#[cfg(test)]
mod tests;
mod types;

pub use crate::domain::lease_holder::{HolderInfo, is_orphan};
pub use apply::*;
pub use queue::*;
pub use storage::*;
pub use types::*;
