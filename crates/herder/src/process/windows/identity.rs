//! Windows process identity prerequisite. This module is intentionally not an
//! execution backend: a birth receipt alone cannot prove job/scope emptiness.
//! Keep the exact process handle across identity inspection and observation.
//! Native verification: rustc --test identity.rs -o identity-tests.exe
//! on a Windows runner; run identity-tests.exe.
#![cfg(windows)]

#[path = "telemetry_identity.rs"]
pub(crate) mod telemetry_identity;

use std::{ffi::c_void, io, os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle}};

type Handle = *mut c_void;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 258;
const WAIT_FAILED: u32 = u32::MAX;

#[repr(C)]
#[derive(Default)]
struct FileTime { low: u32, high: u32 }

#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
    fn GetProcessTimes(process: Handle, creation: *mut FileTime,
        exit: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
    fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Observation {
    Alive,
    Exited,
    DifferentProcess,
}

/// FILETIME from the kernel process creation receipt, not a local wall clock.
/// It is not by itself a cross-boot token. Scope-level identity requires an
/// independently verified boot generation and named-job lifetime evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BirthReceipt {
    pub pid: u32,
    pub creation_filetime: u64,
}

pub(crate) struct ProcessHandle {
    pid: u32,
    handle: OwnedHandle,
}

impl ProcessHandle {
    pub(crate) fn open(pid: u32) -> io::Result<Self> {
        if pid == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid pid"));
        }
        // Never request PROCESS_ALL_ACCESS or terminate privileges simply to
        // read identity. Open failures (including access denied) are not proof
        // that a process or an entire scope is absent.
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: OpenProcess returned a non-null owned handle.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        Ok(Self { pid, handle })
    }

    pub(crate) fn birth(&self) -> io::Result<BirthReceipt> {
        birth(self.handle.as_raw_handle(), self.pid)
    }

    pub(crate) fn observe(&self, expected: BirthReceipt) -> io::Result<Observation> {
        if self.birth()? != expected {
            return Ok(Observation::DifferentProcess);
        }
        // This wait uses the same kernel handle inspected above. Unlike a
        // second PID lookup it cannot silently observe a recycled PID.
        observe_handle(self.handle.as_raw_handle())
    }
}

fn birth(raw: Handle, pid: u32) -> io::Result<BirthReceipt> {
    let (mut creation, mut exit, mut kernel, mut user) = (
        FileTime::default(), FileTime::default(), FileTime::default(), FileTime::default()
    );
    let ok = unsafe { GetProcessTimes(raw, &mut creation, &mut exit, &mut kernel, &mut user) };
    if ok == 0 { return Err(io::Error::last_os_error()); }
    let creation_filetime = (u64::from(creation.high) << 32) | u64::from(creation.low);
    if creation_filetime == 0 {
        return Err(io::Error::other("process creation receipt unavailable"));
    }
    Ok(BirthReceipt { pid, creation_filetime })
}

fn observe_handle(raw: Handle) -> io::Result<Observation> {
    match unsafe { WaitForSingleObject(raw, 0) } {
        WAIT_OBJECT_0 => Ok(Observation::Exited),
        WAIT_TIMEOUT => Ok(Observation::Alive),
        WAIT_FAILED => Err(io::Error::last_os_error()),
        _ => Err(io::Error::other("unexpected process wait result")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn exact_current_process_and_mismatched_birth() {
        let handle = ProcessHandle::open(std::process::id()).unwrap();
        let receipt = handle.birth().unwrap();
        assert_eq!(receipt.pid, std::process::id());
        assert_eq!(handle.observe(receipt).unwrap(), Observation::Alive);
        let mut wrong = receipt;
        wrong.creation_filetime ^= 1;
        assert_eq!(handle.observe(wrong).unwrap(), Observation::DifferentProcess);
        wrong = receipt;
        wrong.pid ^= 1;
        assert_eq!(handle.observe(wrong).unwrap(), Observation::DifferentProcess);
    }

    #[test]
    fn child_exit_observed_on_same_handle_retained_after_wait() {
        // Only a disposable child of this test, never a system process.
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::disposable_child"])
            .spawn().unwrap();
        let receipt = birth(child.as_raw_handle(), child.id()).unwrap();
        assert_eq!(receipt.pid, child.id());
        assert!(child.wait().unwrap().success());
        assert_eq!(observe_handle(child.as_raw_handle()).unwrap(), Observation::Exited);
        assert_eq!(birth(child.as_raw_handle(), child.id()).unwrap(), receipt);
    }

    #[test]
    fn disposable_child() {}

    #[test]
    fn invalid_pid_not_treated_as_an_absence_receipt() {
        assert!(matches!(ProcessHandle::open(0), Err(e) if e.kind() == io::ErrorKind::InvalidInput));
    }
}
