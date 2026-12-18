//! Darwin libproc and sysctl edge: raw FFI, process and coalition reads. Effects only.

use super::types::*;
use std::{
    ffi::{CStr, c_void},
    io,
    mem::{size_of, zeroed},
    sync::OnceLock,
};

#[link(name = "proc")]
unsafe extern "C" {
    pub(super) fn proc_pidinfo(
        pid: i32,
        flavor: i32,
        arg: u64,
        buffer: *mut c_void,
        size: i32,
    ) -> i32;
    pub(super) fn proc_listallpids(buffer: *mut c_void, size: i32) -> i32;
}

pub(super) fn native_apis() -> io::Result<NativeApis> {
    static APIS: OnceLock<Option<NativeApis>> = OnceLock::new();
    let apis = APIS.get_or_init(|| unsafe {
        let usage = libc::dlsym(
            libc::RTLD_DEFAULT,
            c"coalition_info_resource_usage".as_ptr(),
        );
        let signal = libc::dlsym(libc::RTLD_DEFAULT, c"proc_signal_with_audittoken".as_ptr());
        if usage.is_null() || signal.is_null() {
            None
        } else {
            Some(NativeApis {
                usage: std::mem::transmute::<*mut c_void, UsageFn>(usage),
                signal: std::mem::transmute::<*mut c_void, SignalFn>(signal),
            })
        }
    });
    apis.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "Darwin coalition accounting and generation-bound signalling APIs are required",
        )
    })
}
pub(super) fn boot_id() -> io::Result<String> {
    let mut bytes = [0_u8; 128];
    let mut len = bytes.len();
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            bytes.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if len == 0 || len > bytes.len() {
        return Err(io::Error::other("invalid boot identity"));
    }
    let value = CStr::from_bytes_until_nul(&bytes[..len])
        .map_err(io::Error::other)?
        .to_str()
        .map_err(io::Error::other)?;
    if value.len() != 36 || !value.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return Err(io::Error::other("invalid boot identity"));
    }
    Ok(format!("darwin:{}", value.to_ascii_lowercase()))
}
pub(super) fn process_info(pid: u32) -> io::Result<ProcessInfo> {
    if pid == 0 || pid > i32::MAX as u32 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid pid"));
    }
    let mut info: ProcessInfo = unsafe { zeroed() };
    let count = unsafe {
        proc_pidinfo(
            pid as i32,
            PROC_PIDT_BSDINFOWITHUNIQID,
            0,
            (&mut info as *mut ProcessInfo).cast(),
            size_of::<ProcessInfo>() as i32,
        )
    };
    if count == 0 {
        let e = io::Error::last_os_error();
        return Err(if e.raw_os_error() == Some(libc::ESRCH) {
            io::Error::new(io::ErrorKind::NotFound, "process absent")
        } else {
            e
        });
    }
    if count != size_of::<ProcessInfo>() as i32 || info.bsd.pid != pid || info.unique.unique_id == 0
    {
        return Err(io::Error::other("unsupported Darwin process identity ABI"));
    }
    Ok(info)
}
pub(super) fn coalition_id(pid: u32) -> io::Result<u64> {
    let mut info: CoalitionInfo = unsafe { zeroed() };
    let count = unsafe {
        proc_pidinfo(
            pid as i32,
            PROC_PIDCOALITIONINFO,
            0,
            (&mut info as *mut CoalitionInfo).cast(),
            size_of::<CoalitionInfo>() as i32,
        )
    };
    if count == 0 {
        return Err(io::Error::last_os_error());
    }
    if count != size_of::<CoalitionInfo>() as i32 || info.ids[0] == 0 {
        return Err(io::Error::other("unsupported Darwin coalition ABI"));
    }
    Ok(info.ids[0])
}
pub(super) fn task_counts(id: u64) -> io::Result<TaskCounts> {
    let mut counts = TaskCounts::default();
    // The kernel copies MIN(supplied size, current ABI size). Only the original
    // two u64 counters are requested; later kernel struct additions are harmless.
    if unsafe {
        (native_apis()?.usage)(
            id,
            (&mut counts as *mut TaskCounts).cast(),
            size_of::<TaskCounts>(),
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    counts.active()?;
    Ok(counts)
}
