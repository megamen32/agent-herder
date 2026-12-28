//! Advisory FIFO leases. The two JSONL files are authoritative; readers never
//! need a database or the daemon. All times are Unix seconds.

#[cfg(test)]
mod agent_tests;
mod apply;
pub mod hold;
mod liveness;
mod mark;
mod notice;
mod overview;
mod queue;
mod scan;
mod storage;
#[cfg(test)]
mod tests;
mod turn;
mod types;

pub use crate::domain::lease_holder::{HolderInfo, is_orphan};
pub use apply::*;
pub use liveness::local_host;
pub use mark::mark;
pub use notice::{TOPIC, advice, letter};
pub use overview::overview;
pub use queue::*;
pub use scan::LiveScan;
pub use storage::*;
pub use turn::{TURNS, address, guess, meanwhile, member, told, turn_letter};
pub use types::*;
