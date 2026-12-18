//! Darwin process identity: capture, observe, and enumerate tree members.

use super::super::{ProcessIdentity, ProcessObservation};
use super::ffi::*;
use super::types::*;
use std::io;

pub fn capture_process(pid: u32, node_ref: &str) -> io::Result<ProcessIdentity> {
    let boot_id = boot_id()?;
    let info = process_info(pid)?;
    Ok(ProcessIdentity {
        node_ref: node_ref.into(),
        boot_id,
        pid,
        start_ticks: info.unique.unique_id,
    })
}
pub fn observe_process(expected: &ProcessIdentity) -> ProcessObservation {
    match boot_id() {
        Ok(current) if current != expected.boot_id => return ProcessObservation::Gone,
        Err(_) => return ProcessObservation::Unknown,
        _ => (),
    }
    match process_info(expected.pid) {
        Ok(info) if info.unique.unique_id != expected.start_ticks || info.bsd.status == SZOMB => {
            ProcessObservation::Gone
        }
        Ok(_) => ProcessObservation::Alive,
        Err(e) if e.kind() == io::ErrorKind::NotFound => ProcessObservation::Gone,
        Err(_) => ProcessObservation::Unknown,
    }
}
pub(crate) fn boot_changed(expected: &str) -> bool {
    boot_id().is_ok_and(|current| current != expected)
}

pub(super) fn all_pids() -> io::Result<Vec<u32>> {
    let estimate = unsafe { proc_listallpids(std::ptr::null_mut(), 0) };
    if estimate <= 0 {
        return Err(io::Error::last_os_error());
    }
    let mut capacity = (estimate as usize).saturating_add(128);
    loop {
        if capacity > MAX_PIDS {
            return Err(io::Error::other("process snapshot exceeds bound"));
        }
        let mut pids = vec![0_i32; capacity];
        let count = unsafe { proc_listallpids(pids.as_mut_ptr().cast(), (pids.len() * 4) as i32) };
        if count <= 0 {
            return Err(io::Error::last_os_error());
        }
        if count as usize >= capacity {
            capacity = capacity.saturating_mul(2);
            continue;
        }
        pids.truncate(count as usize);
        return Ok(pids
            .into_iter()
            .filter(|p| *p > 0)
            .map(|p| p as u32)
            .collect());
    }
}
pub(crate) fn descendants(worker_pid: u32, node_ref: &str) -> io::Result<Vec<ProcessIdentity>> {
    if worker_pid != std::process::id() {
        return Err(io::Error::other("foreign supervisor"));
    }
    let cid = coalition_id(worker_pid)?;
    let boot = boot_id()?;
    let mut members = Vec::new();
    for pid in all_pids()? {
        if pid == worker_pid || coalition_id(pid).ok() != Some(cid) {
            continue;
        }
        let Ok(info) = process_info(pid) else {
            continue;
        };
        if info.bsd.status == SZOMB || coalition_id(pid).ok() != Some(cid) {
            continue;
        }
        let Ok(check) = process_info(pid) else {
            continue;
        };
        if check.unique.unique_id != info.unique.unique_id {
            continue;
        }
        members.push(ProcessIdentity {
            node_ref: node_ref.into(),
            boot_id: boot.clone(),
            pid,
            start_ticks: info.unique.unique_id,
        });
    }
    Ok(members)
}
