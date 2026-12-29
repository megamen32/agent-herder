//! Darwin supervision uses a private launchd resource coalition. The kernel
//! accounts forks and execs in that scope even after setsid or reparenting.
//! Process enumeration is only an observation/signalling aid, never an empty
//! tree proof. Private libproc APIs are capability checked before any command.

mod ffi;
mod identity;
mod launch;
mod launchctl;
mod scope;
mod signal;
#[cfg(test)]
mod tests;
mod types;

pub use identity::{capture_process, observe_process};
pub(crate) use identity::{boot_changed, descendants};
pub(crate) use launch::*;
pub(crate) use scope::*;
pub(crate) use signal::*;
