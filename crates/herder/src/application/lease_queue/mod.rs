//! Advisory FIFO leases. The two JSONL files are authoritative; readers never
//! need a database or the daemon. All times are Unix seconds.
//! The portable decisions do not confer a lease. Native storage and liveness
//! are exposed only where the existing lock and two-file replacement apply.

#[cfg(all(test, unix))]
mod agent_tests;
#[cfg(unix)]
mod apply;
pub mod hold;
#[cfg(unix)]
mod liveness;
#[cfg(unix)]
mod mark;
mod notice;
mod overview;
mod queue;
#[cfg(unix)]
mod scan;
#[cfg(unix)]
mod storage;
#[cfg(all(test, unix))]
mod tests;
mod turn;
mod types;

pub use crate::domain::lease_holder::{HolderInfo, is_orphan};
#[cfg(unix)]
pub use apply::*;
#[cfg(unix)]
pub use liveness::local_host;
#[cfg(unix)]
pub use mark::mark;
pub use notice::{TOPIC, advice, letter};
pub use overview::overview;
pub use queue::*;
#[cfg(unix)]
pub use scan::LiveScan;
#[cfg(unix)]
pub use storage::*;
pub use turn::{TURNS, address, guess, meanwhile, member, told, turn_letter};
pub use types::*;
