//! Native prerequisite: a single launch into an unnamed, privately retained
//! Job Object using creation-time JOB_LIST. No PID-based termination,
//! untrusted named-job reopen, or assertion of recovery after owner death.
//! Independent Windows tests: rustc --edition 2024 --test job.rs -o job-tests.exe
#![cfg(windows)]

#[cfg(all(test, feature = "owned-stdio-proof"))]
#[path = "stdio.rs"]
pub(crate) mod stdio;

use std::{
    ffi::{OsStr, c_void},
    io,
    mem::{size_of, zeroed},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{null, null_mut},
};

type Handle = *mut c_void;
const JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION: i32 = 1;
const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
const JOB_OBJECT_LIMIT_BREAKAWAY_OK: u32 = 0x0800;
const JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK: u32 = 0x1000;
const PROC_THREAD_ATTRIBUTE_JOB_LIST: usize = 0x0002_000d;
const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
const CREATE_SUSPENDED: u32 = 0x0000_0004;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 258;
const WAIT_FAILED: u32 = u32::MAX;
const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
const ABORT_EXIT: u32 = 1;

#[repr(C)]
#[derive(Default)]
struct BasicLimits {
    per_process_user_time: i64,
    per_job_user_time: i64,
    flags: u32,
    min_working_set: usize,
    max_working_set: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[repr(C)]
#[derive(Default)]
struct IoCounters {
    read_operations: u64,
    write_operations: u64,
    other_operations: u64,
    read_bytes: u64,
    write_bytes: u64,
    other_bytes: u64,
}

#[repr(C)]
#[derive(Default)]
struct ExtendedLimits {
    basic: BasicLimits,
    io: IoCounters,
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory: usize,
    peak_job_memory: usize,
}

#[repr(C)]
#[derive(Default)]
struct BasicAccounting {
    total_user_time: i64,
    total_kernel_time: i64,
    period_user_time: i64,
    period_kernel_time: i64,
    total_page_faults: u32,
    total_processes: u32,
    active_processes: u32,
    total_terminated_processes: u32,
}

#[repr(C)]
struct StartupInfo {
    size: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    x: u32,
    y: u32,
    x_size: u32,
    y_size: u32,
    x_chars: u32,
    y_chars: u32,
    fill: u32,
    flags: u32,
    show_window: u16,
    reserved_bytes: u16,
    reserved2: *mut u8,
    stdin: Handle,
    stdout: Handle,
    stderr: Handle,
}

#[repr(C)]
struct StartupInfoEx {
    startup: StartupInfo,
    attributes: *mut c_void,
}

#[repr(C)]
struct ProcessInfo {
    process: Handle,
    thread: Handle,
    pid: u32,
    thread_id: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> Handle;
    fn SetInformationJobObject(job: Handle, kind: i32, info: *const c_void, len: u32) -> i32;
    fn QueryInformationJobObject(job: Handle, kind: i32, info: *mut c_void,
        len: u32, returned: *mut u32) -> i32;
    fn IsProcessInJob(process: Handle, job: Handle, result: *mut i32) -> i32;
    fn TerminateJobObject(job: Handle, exit_code: u32) -> i32;
    fn InitializeProcThreadAttributeList(list: *mut c_void, count: u32, flags: u32,
        size: *mut usize) -> i32;
    fn UpdateProcThreadAttribute(list: *mut c_void, flags: u32, attribute: usize,
        value: *mut c_void, size: usize, previous: *mut c_void,
        returned: *mut usize) -> i32;
    fn DeleteProcThreadAttributeList(list: *mut c_void);
    fn CreateProcessW(application: *const u16, command: *mut u16,
        process_attributes: *const c_void, thread_attributes: *const c_void,
        inherit_handles: i32, flags: u32, environment: *const c_void,
        directory: *const u16, startup: *mut StartupInfo, process: *mut ProcessInfo) -> i32;
    fn ResumeThread(thread: Handle) -> u32;
    fn TerminateProcess(process: Handle, exit_code: u32) -> i32;
    fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
    fn GetExitCodeProcess(process: Handle, code: *mut u32) -> i32;
    fn GetProcessId(process: Handle) -> u32;
}

fn bool_result(ok: i32) -> io::Result<()> {
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
    let v: Vec<_> = value.encode_wide().collect();
    if v.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "embedded NUL"));
    }
    Ok(v)
}

// The documented Microsoft C-runtime argv quoting rule. Preserve UTF-16,
// including non-Unicode filenames; do not invoke a shell (explicit application).
fn append_argument(line: &mut Vec<u16>, value: &OsStr) -> io::Result<()> {
    let data = wide(value)?;
    let slash = b'\\' as u16;
    let quote = b'"' as u16;
    line.push(quote);
    let mut slashes = 0;
    for ch in data {
        if ch == slash {
            slashes += 1;
        } else {
            if ch == quote {
                line.extend(std::iter::repeat_n(slash, 2 * slashes + 1));
            } else {
                line.extend(std::iter::repeat_n(slash, slashes));
            }
            line.push(ch);
            slashes = 0;
        }
    }
    line.extend(std::iter::repeat_n(slash, 2 * slashes));
    line.push(quote);
    Ok(())
}

fn command_line(executable: &Path, args: &[&OsStr]) -> io::Result<Vec<u16>> {
    // No ambiguous application lookup or cmd.exe association expansion.
    if !executable.is_absolute() ||
        !executable.extension().is_some_and(|ext| ext.eq_ignore_ascii_case(OsStr::new("exe")))
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "absolute .exe required"));
    }
    let mut line = Vec::new();
    append_argument(&mut line, executable.as_os_str())?;
    for arg in args {
        line.push(b' ' as u16);
        append_argument(&mut line, arg)?;
    }
    line.push(0);
    if line.len() > 32767 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "command line too long"));
    }
    Ok(line)
}

struct Attributes {
    // usize alignment matches native pointer alignment for the opaque list.
    memory: Vec<usize>,
}
impl Attributes {
    fn new(count: u32) -> io::Result<Self> {
        let mut size = 0;
        let initial = unsafe { InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size) };
        let initial_error = io::Error::last_os_error();
        if initial != 0 || initial_error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER)
            || size == 0 || size > 1_048_576
        {
            return Err(io::Error::other("attribute list sizing failed"));
        }
        let mut memory = vec![0usize; size.div_ceil(size_of::<usize>())];
        bool_result(unsafe {
            InitializeProcThreadAttributeList(memory.as_mut_ptr().cast(), count, 0, &mut size)
        })?;
        Ok(Self { memory })
    }

    fn ptr(&mut self) -> *mut c_void { self.memory.as_mut_ptr().cast() }

    fn job_list(&mut self, handle_list: &mut [Handle; 1]) -> io::Result<()> {
        bool_result(unsafe { UpdateProcThreadAttribute(self.ptr(), 0,
            PROC_THREAD_ATTRIBUTE_JOB_LIST, handle_list.as_mut_ptr().cast(),
            size_of::<[Handle; 1]>(), null_mut(), null_mut()) })
    }
}
impl Drop for Attributes {
    fn drop(&mut self) {
        // Only constructed after successful initialization.
        unsafe { DeleteProcThreadAttributeList(self.ptr()) };
    }
}

fn in_job(process: Handle, job: Handle) -> io::Result<bool> {
    let mut member = 0;
    bool_result(unsafe { IsProcessInJob(process, job, &mut member) })?;
    Ok(member != 0)
}

/// Retained unnamed job: never opens a job by a caller-provided name and never
/// exports/duplicates its handle. This is a containment primitive, not a
/// complete same-user security boundary or persistent owner authority.
pub(crate) struct OwnedJob {
    handle: OwnedHandle,
    launch_attempted: bool,
}

impl OwnedJob {
    pub(crate) fn new() -> io::Result<Self> {
        // A null SECURITY_ATTRIBUTES makes this handle non-inheritable.
        // An unnamed object cannot be accidentally adopted on name collision.
        let raw = unsafe { CreateJobObjectW(null(), null()) };
        if raw.is_null() { return Err(io::Error::last_os_error()); }
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut limits = ExtendedLimits::default();
        limits.basic.flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        bool_result(unsafe { SetInformationJobObject(raw,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION, (&limits as *const ExtendedLimits).cast(),
            size_of::<ExtendedLimits>() as u32) })?;
        // Verify exact configured flags on the same retained kernel object.
        let mut confirmed = ExtendedLimits::default();
        bool_result(unsafe { QueryInformationJobObject(raw,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION, (&mut confirmed as *mut ExtendedLimits).cast(),
            size_of::<ExtendedLimits>() as u32, null_mut()) })?;
        let flags = confirmed.basic.flags;
        if flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE == 0 ||
            flags & (JOB_OBJECT_LIMIT_BREAKAWAY_OK | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK) != 0
        {
            return Err(io::Error::other("private job retention/breakaway limits not proven"));
        }
        Ok(Self { handle, launch_attempted: false })
    }

    pub(crate) fn active_processes(&self) -> io::Result<u32> {
        let mut accounting = BasicAccounting::default();
        bool_result(unsafe { QueryInformationJobObject(self.handle.as_raw_handle(),
            JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION,
            (&mut accounting as *mut BasicAccounting).cast(),
            size_of::<BasicAccounting>() as u32, null_mut()) })?;
        Ok(accounting.active_processes)
    }

    /// Launch at most once. Job assignment is requested as part of process
    /// creation; the primary thread remains suspended until same-handle
    /// membership has independently been verified. A failed/interrupted call
    /// is not a warrant to repeat this launch or certify historical emptiness.
    pub(crate) fn start(&mut self, executable: &Path, args: &[&OsStr]) -> io::Result<OwnedChild> {
        if self.launch_attempted {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "job launch already attempted"));
        }
        let mut application = wide(executable.as_os_str())?;
        application.push(0);
        let mut command = command_line(executable, args)?;
        let mut handles = [self.handle.as_raw_handle()];
        // The value array lives until after Attributes is destroyed.
        let mut attributes = Attributes::new(1)?;
        attributes.job_list(&mut handles)?;
        // These C structs intentionally start zeroed; all fields are scalars
        // or nullable native pointers. Size must be sizeof(STARTUPINFOEXW).
        let mut startup: StartupInfoEx = unsafe { zeroed() };
        startup.startup.size = size_of::<StartupInfoEx>() as u32;
        startup.attributes = attributes.ptr();
        let mut process: ProcessInfo = unsafe { zeroed() };
        self.launch_attempted = true;
        bool_result(unsafe { CreateProcessW(application.as_ptr(), command.as_mut_ptr(),
            null(), null(), 0, EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED,
            null(), null(), &mut startup.startup, &mut process) })?;

        self.finish_suspended_launch(process)
    }

    fn finish_suspended_launch(&self, process: ProcessInfo) -> io::Result<OwnedChild> {
        self.finish_suspended_launch_with(process, |_| Ok(()))
    }

    fn finish_suspended_launch_with(
        &self, process: ProcessInfo, verify: impl FnOnce(Handle) -> io::Result<()>,
    ) -> io::Result<OwnedChild> {
        // Success returns two owned handles. Never look them up again by PID.
        let process_handle = unsafe { OwnedHandle::from_raw_handle(process.process) };
        let thread_handle = unsafe { OwnedHandle::from_raw_handle(process.thread) };
        let verify_and_resume = (|| {
            if !in_job(process_handle.as_raw_handle(), self.handle.as_raw_handle())? {
                return Err(io::Error::other("creation-time job membership not proven"));
            }
            verify(process_handle.as_raw_handle())?;
            match unsafe { ResumeThread(thread_handle.as_raw_handle()) } {
                1 => Ok(()), // exactly the suspended primary thread resumes
                u32::MAX => Err(io::Error::last_os_error()),
                _ => Err(io::Error::other("unexpected primary thread suspension count")),
            }
        })();
        if let Err(error) = verify_and_resume {
            // Abort only the *returned child handle* and the exact owned job.
            // If either operation fails, report failure and never claim that
            // all children are gone here. Dropping the job adds kill-on-close.
            let child_abort = unsafe { TerminateProcess(process_handle.as_raw_handle(), ABORT_EXIT) };
            let job_abort = unsafe { TerminateJobObject(self.handle.as_raw_handle(), ABORT_EXIT) };
            return Err(io::Error::other(format!(
                "suspended launch verification failed: {error}; child abort={child_abort}; job abort={job_abort}"
            )));
        }
        Ok(OwnedChild { handle: process_handle })
    }

    /// Force termination only through the retained owned Job Object. Not an
    /// arbitrary PID stop; success reports submission, not terminal evidence.
    pub(crate) fn terminate(&mut self) -> io::Result<()> {
        self.launch_attempted = true;
        bool_result(unsafe { TerminateJobObject(self.handle.as_raw_handle(), ABORT_EXIT) })
    }

    #[cfg(test)]
    fn contains(&self, process: Handle) -> io::Result<bool> {
        in_job(process, self.handle.as_raw_handle())
    }
}

pub(crate) struct OwnedChild { handle: OwnedHandle }
impl OwnedChild {
    pub(crate) fn process_id(&self) -> io::Result<u32> {
        let pid = unsafe { GetProcessId(self.handle.as_raw_handle()) };
        if pid == 0 { Err(io::Error::last_os_error()) } else { Ok(pid) }
    }
    pub(crate) fn wait_exit(&self, timeout_ms: u32) -> io::Result<Option<u32>> {
        match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), timeout_ms) } {
            WAIT_OBJECT_0 => {
                let mut code = 0;
                bool_result(unsafe { GetExitCodeProcess(self.handle.as_raw_handle(), &mut code) })?;
                Ok(Some(code))
            }
            WAIT_TIMEOUT => Ok(None),
            WAIT_FAILED => Err(io::Error::last_os_error()),
            _ => Err(io::Error::other("unexpected process wait result")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{process::{Child, Command}, thread, time::{Duration, Instant}};
    use std::os::windows::process::CommandExt;

    fn fixture_name(leaf: &str) -> String {
        let path = module_path!().split_once("::").map(|(_, p)| p).unwrap_or("");
        format!("{path}::{leaf}")
    }
    fn start_fixture(job: &mut OwnedJob, name: &str) -> OwnedChild {
        let exe = std::env::current_exe().unwrap();
        let name = fixture_name(name);
        job.start(&exe, &[OsStr::new("--ignored"), OsStr::new("--exact"), OsStr::new(&name)]).unwrap()
    }
    fn await_members(job: &OwnedJob, count: u32) {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let actual = job.active_processes().unwrap();
            if actual == count { return; }
            assert!(Instant::now() < deadline, "wanted {count} job members, got {actual}");
            thread::sleep(Duration::from_millis(25));
        }
    }

    #[test]
    #[ignore]
    fn fixture_leaf() {
        thread::sleep(Duration::from_secs(30));
    }

    #[test]
    #[ignore]
    fn fixture_parent() {
        let mut grandchild = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact"]).arg(fixture_name("fixture_leaf")).spawn().unwrap();
        assert!(grandchild.wait().unwrap().success());
    }

    #[test]
    #[ignore]
    fn fixture_breakaway() {
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        match Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact"]).arg(fixture_name("fixture_leaf"))
            .creation_flags(CREATE_BREAKAWAY_FROM_JOB).spawn()
        {
            Err(error) => assert_eq!(error.raw_os_error(), Some(5)),
            Ok(mut child) => {
                // Unexpected child is still only our disposable fixture.
                let _ = child.kill();
                let _ = child.wait();
                panic!("private job allowed a descendant to escape");
            }
        }
    }

    struct Outside(Child);
    impl Drop for Outside {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn same_job_retains_child_and_grandchild_and_does_not_stop_outside_process() {
        let exe = std::env::current_exe().unwrap();
        let mut outside = Outside(Command::new(&exe)
            .args(["--ignored", "--exact"]).arg(fixture_name("fixture_leaf")).spawn().unwrap());
        let mut job = OwnedJob::new().unwrap();
        assert_eq!(job.active_processes().unwrap(), 0);
        let child = start_fixture(&mut job, "fixture_parent");
        assert!(job.contains(child.handle.as_raw_handle()).unwrap());
        assert!(!job.contains(outside.0.as_raw_handle()).unwrap());
        await_members(&job, 2);
        job.terminate().unwrap();
        assert_eq!(child.wait_exit(8000).unwrap(), Some(ABORT_EXIT));
        await_members(&job, 0);
        assert!(outside.0.try_wait().unwrap().is_none());
    }

    #[test]
    fn close_only_owned_job_kills_member_but_retained_child_handle_survives_for_proof() {
        let child;
        {
            let mut job = OwnedJob::new().unwrap();
            child = start_fixture(&mut job, "fixture_leaf");
            await_members(&job, 1);
            assert!(child.wait_exit(0).unwrap().is_none());
        } // non-inherited last job handle closes; kernel enforces kill-on-close
        assert!(child.wait_exit(8000).unwrap().is_some());
    }

    #[test]
    fn breakaway_is_rejected_by_native_job() {
        let mut job = OwnedJob::new().unwrap();
        let child = start_fixture(&mut job, "fixture_breakaway");
        assert_eq!(child.wait_exit(8000).unwrap(), Some(0));
        await_members(&job, 0);
    }

    #[test]
    fn no_second_launch_after_attempt() {
        let mut job = OwnedJob::new().unwrap();
        let exe = std::env::current_exe().unwrap();
        let child = start_fixture(&mut job, "fixture_leaf");
        let err = job.start(&exe, &[]).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        job.terminate().unwrap();
        assert_eq!(child.wait_exit(8000).unwrap(), Some(ABORT_EXIT));
        await_members(&job, 0);
    }

    #[test]
    fn failed_create_never_replays_same_job() {
        let mut job = OwnedJob::new().unwrap();
        let exe = std::env::current_exe().unwrap();
        let missing = exe.join("missing.exe"); // a file cannot have descendants
        assert!(job.start(&missing, &[]).is_err());
        let err = job.start(&exe, &[]).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        // Current retained job has no active members; this is not a historical
        // proof that an interrupted CreateProcess call returned no effect.
        assert_eq!(job.active_processes().unwrap(), 0);
    }

    #[test]
    #[cfg(target_arch = "x86_64")]
    fn win64_ffi_layouts_match_sdk() {
        assert_eq!(size_of::<BasicLimits>(), 64);
        assert_eq!(size_of::<IoCounters>(), 48);
        assert_eq!(size_of::<ExtendedLimits>(), 144);
        assert_eq!(size_of::<BasicAccounting>(), 48);
        assert_eq!(size_of::<StartupInfo>(), 104);
        assert_eq!(size_of::<StartupInfoEx>(), 112);
        assert_eq!(size_of::<ProcessInfo>(), 24);
    }

    #[test]
    fn utf16_quoting_and_nul_rejection() {
        let mut line = Vec::new();
        append_argument(&mut line, OsStr::new("x y\\")).unwrap();
        assert_eq!(String::from_utf16(&line).unwrap(), "\"x y\\\\\"");
        line.clear();
        append_argument(&mut line, OsStr::new("a\"b")).unwrap();
        assert_eq!(String::from_utf16(&line).unwrap(), "\"a\\\"b\"");
        assert!(wide(OsStr::new("a\0b")).is_err());
        assert!(command_line(Path::new("relative.exe"), &[]).is_err());
    }
}
