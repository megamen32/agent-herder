//! Herder-owned supervised executions. Authorization belongs to the application.
//! This module never acquires resource ownership or delivers agent messages.
#[cfg(target_os = "macos")]
mod darwin;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
use darwin as platform;
#[cfg(target_os = "linux")]
use linux as platform;
pub mod arenas;
pub(crate) mod durable_turn;
pub mod isolation;
mod native_io;
mod native_spawn;
pub mod remote;
mod remote_controller;
mod remote_deadline;
mod remote_endpoint;
pub mod scratch;
pub mod scratch_policy;
pub(crate) mod storage;
mod types;
mod worker;
pub mod worker_cli;

pub use native_spawn::run as run_isolated_child;
pub use platform::{capture_process, observe_process};

/// End only the recorded local process. The Linux backend pins its generation
/// with a pidfd before signalling; never fall back to a bare numeric PID.
#[cfg(target_os = "linux")]
pub(crate) fn terminate_recorded_process(process: &ProcessIdentity) -> std::io::Result<()> {
    linux::signal_identity(process, libc::SIGKILL)
}
pub use remote_controller::{remote_source_evidence, remote_terminal_observed_at};
pub use remote_deadline::run_deadline_watchdog;
pub use remote_endpoint::remote_endpoint;
pub use storage::{ExecutionStore, execution_ref_for};
pub use types::*;
pub use worker::{ExecutionHooks, NoopHooks, run_worker, run_worker_with_hooks};

pub(crate) fn child_exited_without_reap(pid: u32) -> std::io::Result<bool> {
    #[cfg(unix)]
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        if libc::waitid(
            libc::P_PID,
            pid,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        ) == -1
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(info.si_pid() != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        Ok(false)
    }
}

pub fn unix_millis() -> std::io::Result<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|v| v.as_millis().min(u64::MAX as u128) as u64)
        .map_err(|_| std::io::Error::other("system clock unavailable"))
}
