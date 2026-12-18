//! Darwin supervisor constants, ABI layouts, and native API function-pointer types.

use std::{ffi::c_void, io};

pub(super) const PROC_PIDT_BSDINFOWITHUNIQID: i32 = 18;
pub(super) const PROC_PIDCOALITIONINFO: i32 = 20;
pub(super) const SZOMB: u32 = 5;
pub(super) const MAX_PIDS: usize = 131_072;
pub(super) const DOMAIN_ENV: &str = "HERDER_EXECUTION_LAUNCHD_DOMAIN";
pub(super) const LABEL_ENV: &str = "HERDER_EXECUTION_LAUNCHD_LABEL";

// These fixed ABI layouts are defined in Apple's proc_info(_private).h.
// BSD and unique identity are deliberately read in one proc_pidinfo call.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct BsdInfo {
    pub(super) flags: u32,
    pub(super) status: u32,
    pub(super) xstatus: u32,
    pub(super) pid: u32,
    pub(super) ppid: u32,
    pub(super) uid: u32,
    pub(super) gid: u32,
    pub(super) ruid: u32,
    pub(super) rgid: u32,
    pub(super) svuid: u32,
    pub(super) svgid: u32,
    pub(super) reserved: u32,
    pub(super) comm: [u8; 16],
    pub(super) name: [u8; 32],
    pub(super) nfiles: u32,
    pub(super) pgid: u32,
    pub(super) pjobc: u32,
    pub(super) tdev: u32,
    pub(super) tpgid: u32,
    pub(super) nice: i32,
    pub(super) start_sec: u64,
    pub(super) start_usec: u64,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct UniqueInfo {
    pub(super) executable_uuid: [u8; 16],
    pub(super) unique_id: u64,
    pub(super) parent_unique_id: u64,
    pub(super) idversion: i32,
    pub(super) original_parent_version: i32,
    pub(super) reserved: [u64; 2],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct ProcessInfo {
    pub(super) bsd: BsdInfo,
    pub(super) unique: UniqueInfo,
}
#[repr(C)]
pub(super) struct CoalitionInfo {
    pub(super) ids: [u64; 2],
    pub(super) reserved: [u64; 3],
}
#[repr(C)]
#[derive(Default)]
pub(super) struct TaskCounts {
    pub(super) started: u64,
    pub(super) exited: u64,
}
impl TaskCounts {
    pub(super) fn active(&self) -> io::Result<u64> {
        self.started
            .checked_sub(self.exited)
            .ok_or_else(|| io::Error::other("invalid kernel coalition counters"))
    }
}
const _: () = assert!(size_of::<BsdInfo>() == 136);
const _: () = assert!(size_of::<UniqueInfo>() == 56);
const _: () = assert!(size_of::<ProcessInfo>() == 192);
const _: () = assert!(size_of::<CoalitionInfo>() == 40);

pub(super) type UsageFn = unsafe extern "C" fn(u64, *mut c_void, usize) -> i32;
pub(super) type SignalFn = unsafe extern "C" fn(*const [u32; 8], i32) -> i32;
#[derive(Clone, Copy)]
pub(super) struct NativeApis {
    pub(super) usage: UsageFn,
    pub(super) signal: SignalFn,
}
