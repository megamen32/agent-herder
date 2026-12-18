//! Local host and process liveness checks for lease holders.

use super::types::*;
use crate::domain::lease_holder::is_orphan;
use std::{fs, io};

pub(super) fn local_host() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_owned())
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default()
}
pub(super) fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return true;
    };
    // SAFETY: signal 0 only probes for existence.
    unsafe {
        libc::kill(pid, 0) == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}
pub(super) fn entry_orphaned(e: &Entry) -> bool {
    let host = local_host();
    let alive = e.info.as_ref().and_then(|i| i.pid).is_none_or(pid_alive);
    is_orphan(e.info.as_ref(), &host, alive)
}
