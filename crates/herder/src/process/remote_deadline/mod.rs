//! Per-execution deadline companion, independent of the controller and command
//! worker. It is a transient unit of the existing worker binary, not a daemon.
use super::{
    remote::*,
    remote_endpoint::origin,
    storage::{atomic_json, lock, read_json},
    *,
};
use serde::{Deserialize, Serialize};
use std::{fs, io, path::PathBuf, time::Duration};

mod admission;
mod cutoff;
mod decide;
mod probes;
mod types;
mod watchdog;

#[cfg(test)]
mod tests;

pub(crate) use admission::admit;
pub(crate) use cutoff::{runtime_limit, spawn_cutoff};
pub(crate) use probes::{boot_millis, check_capability};
pub use watchdog::run_deadline_watchdog;
use decide::*;
#[cfg(target_os = "linux")]
use watchdog::{launch_watchdog, open_kill};
use types::*;
