//! Darwin generation-bound signalling of owned processes.

use super::super::ProcessIdentity;
use super::ffi::*;
use super::identity::*;
use super::types::*;
use std::io;

pub(super) fn signal_identity(expected: &ProcessIdentity, cid: u64, signal: i32) -> io::Result<()> {
    if boot_id()? != expected.boot_id {
        return Ok(());
    }
    let info = match process_info(expected.pid) {
        Ok(info) => info,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if info.unique.unique_id != expected.start_ticks || info.bsd.status == SZOMB {
        return Ok(());
    }
    if coalition_id(expected.pid)? != cid || info.bsd.uid != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "process is outside owned coalition or uid",
        ));
    }
    // The kernel looks up pid+pidversion atomically and applies the caller's
    // normal signalling permission. Remaining audit fields confer no authority.
    // An exec may invalidate this generation; ESRCH is safe and the next tick
    // captures its new version while retaining the same unique process ID.
    let mut token = [0_u32; 8];
    token[5] = expected.pid;
    token[7] = info.unique.idversion as u32;
    let error = unsafe { (native_apis()?.signal)(&token, signal) };
    if error == 0 || error == libc::ESRCH {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(error))
    }
}
pub(crate) fn signal_tree(worker_pid: u32, node_ref: &str, signal: i32) -> io::Result<()> {
    let cid = coalition_id(worker_pid)?;
    let members = descendants(worker_pid, node_ref)?;
    for member in members.iter().rev() {
        signal_identity(member, cid, signal)?;
    }
    Ok(())
}
