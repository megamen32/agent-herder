//! Versioned Windows process identity seam. The documented native telemetry
//! API is internal/version-sensitive: capability-check and fail closed, never
//! synthesize a boot time by subtracting an uptime from the wall clock.
//! Query and observe the same retained process handle. Variable telemetry may
//! include trailing strings; only the fixed identity prefix is inspected, and
//! no raw contents, SID, image path or command line is retained or logged.

use super::{Handle, ProcessHandle, Observation, BirthReceipt, observe_handle};
use std::{ffi::c_void, io, os::windows::io::AsRawHandle};

const CLASS_PROCESS_TELEMETRY_ID_INFORMATION: i32 = 64;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xc000_0004_u32 as i32;
const STATUS_BUFFER_TOO_SMALL: i32 = 0xc000_0023_u32 as i32;
const STATUS_BUFFER_OVERFLOW: i32 = 0x8000_0005_u32 as i32;
const FIXED_IDENTITY_PREFIX: usize = 64;
const MAX_QUERY_BYTES: usize = 128 * 1024;
const BOOT_PREFIX: &str = "windows-telemetry-v1:";

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> Handle;
    fn GetProcAddress(module: Handle, name: *const u8) -> *mut c_void;
}

type QueryProcess = unsafe extern "system" fn(Handle, i32, *mut c_void, u32, *mut u32) -> i32;

fn query_api() -> io::Result<QueryProcess> {
    // ntdll is the already-loaded native system library; do not search for or
    // load another DLL. Microsoft documents class 64 and its structure, but
    // warns that the NT query API can change. No static link or fallback.
    let name: Vec<_> = "ntdll.dll".encode_utf16().chain([0]).collect();
    let module = unsafe { GetModuleHandleW(name.as_ptr()) };
    if module.is_null() {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "native telemetry library unavailable"));
    }
    let raw = unsafe { GetProcAddress(module, b"NtQueryInformationProcess\0".as_ptr()) };
    if raw.is_null() {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "native telemetry query unavailable"));
    }
    // SAFETY: this exact exported function has the documented NT query ABI;
    // ntdll is system-owned and remains loaded for the process lifetime.
    Ok(unsafe { std::mem::transmute::<*mut c_void, QueryProcess>(raw) })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct KernelIdentity {
    boot: u32,
    start_key: u64,
    birth: BirthReceipt,
}

fn prefix_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset+4].try_into().unwrap())
}
fn prefix_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset+8].try_into().unwrap())
}

/// Windows x64 little-endian PROCESS_TELEMETRY_ID_INFORMATION prefix:
/// HeaderSize, ProcessId, ProcessStartKey, CreateTime, three remaining process
/// time/sequence fields and session creation time, SessionId, BootId.
fn parse_prefix(bytes: &[u8], birth: BirthReceipt) -> io::Result<KernelIdentity> {
    if bytes.len() < FIXED_IDENTITY_PREFIX {
        return Err(io::Error::other("native telemetry identity prefix truncated"));
    }
    let header = prefix_u32(bytes, 0) as usize;
    let pid = prefix_u32(bytes, 4);
    let start_key = prefix_u64(bytes, 8);
    let create_time = prefix_u64(bytes, 16);
    let boot = prefix_u32(bytes, 60);
    // Header size/version, process id, and independent GetProcessTimes must
    // agree before interpreting the kernel start key / boot generation.
    if header < FIXED_IDENTITY_PREFIX || header > bytes.len() || pid != birth.pid ||
        pid == 0 || start_key == 0 || create_time != birth.creation_filetime ||
        create_time == 0
    {
        return Err(io::Error::other("native telemetry identity mismatch"));
    }
    // BootId zero is not inherently invalid: it can be the first OS boot.
    Ok(KernelIdentity { boot, start_key, birth })
}

fn kernel_identity(handle: &ProcessHandle) -> io::Result<KernelIdentity> {
    let birth = handle.birth()?; // independently query FILETIME, same handle
    let query = query_api()?;
    // Native variable-length result. Bound allocation and only inspect the
    // fixed prefix even if the kernel also returns path/command-line strings.
    let mut buffer_bytes: usize = 4096;
    for _ in 0..3 {
        let mut memory = vec![0u64; buffer_bytes.div_ceil(8)];
        let capacity = memory.len()*8;
        let mut written = 0u32;
        let status = unsafe { query(handle.handle.as_raw_handle(),
            CLASS_PROCESS_TELEMETRY_ID_INFORMATION, memory.as_mut_ptr().cast(),
            capacity as u32, &mut written) };
        let written = written as usize;
        if status == 0 {
            if written < FIXED_IDENTITY_PREFIX || written > capacity {
                return Err(io::Error::other("native telemetry result length invalid"));
            }
            // SAFETY: memory allocation contains at least written bytes;
            // kernel supplied the successful, bounded length. Parse reads only
            // offsets 0 through 63 and never follows returned string offsets.
            let bytes = unsafe { std::slice::from_raw_parts(memory.as_ptr().cast::<u8>(), written) };
            return parse_prefix(bytes, birth);
        }
        if matches!(status, STATUS_INFO_LENGTH_MISMATCH|STATUS_BUFFER_TOO_SMALL|STATUS_BUFFER_OVERFLOW)
            && written > capacity && written <= MAX_QUERY_BYTES
        {
            buffer_bytes = written;
            continue;
        }
        return Err(io::Error::new(io::ErrorKind::Unsupported,
            format!("native telemetry identity unavailable (NTSTATUS 0x{:08x})", status as u32)));
    }
    Err(io::Error::other("native telemetry identity size unstable"))
}

fn current_boot() -> io::Result<u32> {
    let handle = ProcessHandle::open(std::process::id())?;
    let kernel = kernel_identity(&handle)?;
    if handle.observe(kernel.birth)? != Observation::Alive {
        return Err(io::Error::other("current process identity no longer live"));
    }
    Ok(kernel.boot)
}

fn boot_token(boot: u32) -> String { format!("{BOOT_PREFIX}{boot}") }
fn token_boot(token: &str) -> Option<u32> {
    let raw = token.strip_prefix(BOOT_PREFIX)?;
    let value = raw.parse::<u32>().ok()?;
    // Canonical token only: rejects legacy Unix strings, alternate encodings
    // and future versions until a deliberate compatibility boundary exists.
    (boot_token(value) == token).then_some(value)
}

/// Exact field semantics of the existing ProcessIdentity serialization:
/// node_ref, boot_id, pid, start_ticks. A future adapter can construct the
/// existing schema without altering Linux/Darwin receipt decoding. For Windows
/// start_ticks is the kernel ProcessStartKey, NOT a wall-clock duration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IdentityFields {
    pub node_ref: String,
    pub boot_id: String,
    pub pid: u32,
    pub start_ticks: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdentityObservation { Alive, Gone, Unknown }

fn fields(node_ref: &str, boot: u32, identity: KernelIdentity) -> io::Result<IdentityFields> {
    if node_ref.trim().is_empty() || boot != identity.boot || identity.start_key == 0 ||
        identity.birth.pid == 0 || identity.birth.creation_filetime == 0
    {
        return Err(io::Error::other("capture identity not bound to current local boot/node"));
    }
    Ok(IdentityFields { node_ref: node_ref.to_owned(), boot_id: boot_token(boot),
        pid: identity.birth.pid, start_ticks: identity.start_key })
}

/// Capture only from a live process verified on the same retained handle.
/// Do not classify a failed/unsupported query as successful absence.
pub(crate) fn capture_process(pid: u32, local_node: &str) -> io::Result<IdentityFields> {
    let boot = current_boot()?;
    let handle = ProcessHandle::open(pid)?;
    let identity = kernel_identity(&handle)?;
    if handle.observe(identity.birth)? != Observation::Alive {
        return Err(io::Error::other("captured process no longer live"));
    }
    fields(local_node, boot, identity)
}

fn observe_with(
    expected: &IdentityFields, local_node: &str,
    boot: impl FnOnce() -> io::Result<u32>,
    process: impl FnOnce(u32) -> io::Result<(KernelIdentity, Observation)>,
) -> IdentityObservation {
    if local_node.trim().is_empty() || local_node != expected.node_ref ||
        expected.pid == 0 || expected.start_ticks == 0
    {
        return IdentityObservation::Unknown;
    }
    let Some(saved_boot) = token_boot(&expected.boot_id) else {
        return IdentityObservation::Unknown;
    };
    let Ok(actual_boot) = boot() else {
        return IdentityObservation::Unknown;
    };
    if saved_boot != actual_boot {
        // Only a supported, validated current kernel boot source on the same
        // node can prove an earlier boot's process has gone. A counter rollback
        // may mean OS replacement/restore, not the same trusted generation.
        return if actual_boot > saved_boot {
            IdentityObservation::Gone
        } else {
            IdentityObservation::Unknown
        };
    }
    let Ok((identity, status)) = process(expected.pid) else {
        // OpenProcess may fail because access was denied or the PID vanished;
        // conservatively do not infer disappearance from an open failure.
        return IdentityObservation::Unknown;
    };
    if identity.boot != actual_boot || identity.birth.pid != expected.pid ||
        identity.start_key == 0 || identity.birth.creation_filetime == 0 ||
        status == Observation::DifferentProcess
    {
        return IdentityObservation::Unknown;
    }
    if identity.start_key != expected.start_ticks {
        return IdentityObservation::Gone; // exact kernel birth key changed
    }
    match status {
        Observation::Alive => IdentityObservation::Alive,
        Observation::Exited => IdentityObservation::Gone,
        Observation::DifferentProcess => IdentityObservation::Unknown,
    }
}

/// Local node_ref must be supplied by the existing authenticated local store,
/// not copied from an untrusted expected identity. No cross-host match.
pub(crate) fn observe_process(expected: &IdentityFields, local_node: &str) -> IdentityObservation {
    observe_with(expected, local_node, current_boot, |pid| {
        let handle = ProcessHandle::open(pid)?;
        let identity = kernel_identity(&handle)?;
        // Both verification and wait use the same owned process handle.
        let status = observe_handle(handle.handle.as_raw_handle())?;
        Ok((identity, status))
    })
}

#[repr(C)]
#[derive(Default)]
struct ProcessMemoryCountersEx {
    size: u32,
    page_fault_count: u32,
    peak_working_set: usize,
    working_set: usize,
    quota_peak_paged_pool: usize,
    quota_paged_pool: usize,
    quota_peak_nonpaged_pool: usize,
    quota_nonpaged_pool: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn K32GetProcessMemoryInfo(process: Handle, counters: *mut ProcessMemoryCountersEx,
        size: u32) -> i32;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ResourceCounters {
    pub working_set_bytes: u64,
    pub private_commit_bytes: u64,
    pub user_cpu_100ns: u64,
    pub kernel_cpu_100ns: u64,
}

fn filetime_value(value: super::FileTime) -> u64 {
    (u64::from(value.high) << 32) | u64::from(value.low)
}

/// Query only a known, authenticated local identity, using the retained
/// read-only process handle. No process enumeration, pathname heuristics,
/// PROCESS_VM_READ or arbitrary PID resource access. No metric is emitted
/// on identity mismatch, access failure or an exit during observation.
pub(crate) fn read_resources(expected: &IdentityFields, local_node: &str) -> io::Result<ResourceCounters> {
    if local_node.trim().is_empty() || expected.node_ref != local_node ||
        expected.pid == 0 || expected.start_ticks == 0
    {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "resource identity not local"));
    }
    let Some(saved_boot) = token_boot(&expected.boot_id) else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "unsupported resource identity"));
    };
    let boot = current_boot()?;
    if saved_boot != boot {
        return Err(io::Error::other("resource boot mismatch"));
    }
    let handle = ProcessHandle::open(expected.pid)?;
    let identity = kernel_identity(&handle)?;
    if &fields(local_node, boot, identity)? != expected ||
        handle.observe(identity.birth)? != Observation::Alive
    {
        return Err(io::Error::other("resource process identity not live and exact"));
    }

    let mut memory = ProcessMemoryCountersEx::default();
    let size = std::mem::size_of::<ProcessMemoryCountersEx>() as u32;
    memory.size = size;
    let ok = unsafe { K32GetProcessMemoryInfo(handle.handle.as_raw_handle(), &mut memory, size) };
    if ok == 0 { return Err(io::Error::last_os_error()); }
    if memory.size != size {
        return Err(io::Error::other("resource counter structure size mismatch"));
    }
    let (mut creation, mut exit, mut kernel, mut user) = (
        super::FileTime::default(), super::FileTime::default(),
        super::FileTime::default(), super::FileTime::default()
    );
    let ok = unsafe { super::GetProcessTimes(handle.handle.as_raw_handle(),
        &mut creation, &mut exit, &mut kernel, &mut user) };
    if ok == 0 { return Err(io::Error::last_os_error()); }
    if filetime_value(creation) != identity.birth.creation_filetime ||
        observe_handle(handle.handle.as_raw_handle())? != Observation::Alive
    {
        return Err(io::Error::other("resource process changed or exited during sample"));
    }
    Ok(ResourceCounters {
        working_set_bytes: memory.working_set as u64,
        private_commit_bytes: memory.private_usage as u64,
        user_cpu_100ns: filetime_value(user),
        kernel_cpu_100ns: filetime_value(kernel),
    })
}

/// A boot change is only positive evidence when both node and token format
/// match and the current native query succeeds. No guessed wall-clock boot.
pub(crate) fn boot_changed(expected_node: &str, local_node: &str, token: &str) -> bool {
    if local_node.trim().is_empty() || expected_node != local_node {
        return false;
    }
    let Some(expected) = token_boot(token) else { return false; };
    current_boot().is_ok_and(|actual| actual > expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kernel(pid: u32, boot: u32, start_key: u64) -> KernelIdentity {
        KernelIdentity { boot, start_key, birth: BirthReceipt { pid, creation_filetime: 12345 } }
    }
    fn receipt() -> IdentityFields { fields("node-a", 7, kernel(42, 7, 99)).unwrap() }

    #[test]
    fn exact_version_and_schema_fields() {
        let expected = receipt();
        assert_eq!(expected.node_ref, "node-a");
        assert_eq!(expected.boot_id, "windows-telemetry-v1:7");
        assert_eq!(expected.pid, 42);
        assert_eq!(expected.start_ticks, 99);
        assert_eq!(token_boot("windows-telemetry-v1:0"), Some(0));
        for invalid in ["7", "linux-boot", "windows-telemetry-v1:07",
            "windows-telemetry-v1:+7", "windows-telemetry-v2:7",
            "windows-telemetry-v1:4294967296", "windows-telemetry-v1:7\n"]
        {
            assert_eq!(token_boot(invalid), None);
        }
        assert!(fields("node-a", 7, kernel(42, 8, 99)).is_err());
        assert!(fields("", 7, kernel(42, 7, 99)).is_err());
    }

    #[test]
    fn same_scope_and_observation_proof_matrix() {
        let expected = receipt();
        for (observed_key, status, result) in [
            (99, Observation::Alive, IdentityObservation::Alive),
            (99, Observation::Exited, IdentityObservation::Gone),
            (100, Observation::Alive, IdentityObservation::Gone),
            (99, Observation::DifferentProcess, IdentityObservation::Unknown),
        ] {
            assert_eq!(observe_with(&expected, "node-a", || Ok(7), |pid|
                Ok((kernel(pid, 7, observed_key), status))), result);
        }
        assert_eq!(observe_with(&expected, "node-a", || Ok(7), |pid|
            Ok((kernel(pid, 8, 99), Observation::Alive))), IdentityObservation::Unknown);
        assert_eq!(observe_with(&expected, "node-a", || Ok(7), |_| Err(
            io::Error::new(io::ErrorKind::PermissionDenied, "fixture"))), IdentityObservation::Unknown);
        assert_eq!(observe_with(&expected, "node-b", || panic!("foreign node"),
            |_| panic!("foreign node")), IdentityObservation::Unknown);
        assert_eq!(observe_with(&expected, "node-a", || Ok(8),
            |_| panic!("earlier boot must not probe its PID")), IdentityObservation::Gone);
        assert_eq!(observe_with(&expected, "node-a", || Ok(6),
            |_| panic!("counter rollback must not probe its PID")), IdentityObservation::Unknown);
        assert_eq!(observe_with(&expected, "node-a", || Err(io::Error::other("unsupported")),
            |_| panic!("unavailable boot")), IdentityObservation::Unknown);
    }

    #[test]
    fn header_is_bounded_and_cross_checked_against_independent_birth() {
        let birth = BirthReceipt { pid: 42, creation_filetime: 12345 };
        let mut bytes = vec![0; 96];
        bytes[0..4].copy_from_slice(&96u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&42u32.to_le_bytes());
        bytes[8..16].copy_from_slice(&99u64.to_le_bytes());
        bytes[16..24].copy_from_slice(&12345u64.to_le_bytes());
        bytes[60..64].copy_from_slice(&7u32.to_le_bytes());
        assert_eq!(parse_prefix(&bytes, birth).unwrap(), kernel(42, 7, 99));
        assert!(parse_prefix(&bytes[..63], birth).is_err());
        for (offset, wrong) in [(0, 0u32), (4, 41), (8, 0), (16, 12346)] {
            let mut mutated = bytes.clone();
            mutated[offset..offset+4].copy_from_slice(&wrong.to_le_bytes());
            assert!(parse_prefix(&mutated, birth).is_err());
        }
    }

    #[test]
    fn exact_live_process_resource_counters_and_foreign_node_rejection() {
        let own = capture_process(std::process::id(), "local-test-node").unwrap();
        let a = read_resources(&own, "local-test-node").unwrap();
        let b = read_resources(&own, "local-test-node").unwrap();
        assert!(a.working_set_bytes > 0);
        assert!(a.private_commit_bytes > 0);
        assert!(b.user_cpu_100ns >= a.user_cpu_100ns);
        assert!(b.kernel_cpu_100ns >= a.kernel_cpu_100ns);
        assert!(matches!(read_resources(&own,"foreign-node"), Err(e) if
            e.kind() == io::ErrorKind::PermissionDenied));
        let mut wrong = own;
        wrong.start_ticks ^= 1;
        if wrong.start_ticks == 0 { wrong.start_ticks = 2; }
        assert!(read_resources(&wrong, "local-test-node").is_err());
    }

    #[test]
    fn native_current_identity_is_stable_and_observed_on_exact_process_handle() {
        let own = std::process::id();
        let a = capture_process(own, "local-test-node").expect("Windows class64 capability");
        let b = capture_process(own, "local-test-node").unwrap();
        assert_eq!(a,b);
        assert!(token_boot(&a.boot_id).is_some());
        assert!(!boot_changed("local-test-node", "local-test-node", &a.boot_id));
        assert_eq!(observe_process(&a, "local-test-node"), IdentityObservation::Alive);
        assert_eq!(observe_process(&a, "wrong-node"), IdentityObservation::Unknown);
        let mut wrong = a.clone();
        wrong.start_ticks ^= 1;
        if wrong.start_ticks == 0 { wrong.start_ticks = 2; }
        assert_eq!(observe_process(&wrong, "local-test-node"), IdentityObservation::Gone);
        wrong = a;
        wrong.boot_id = "legacy-linux-boot".into();
        assert_eq!(observe_process(&wrong, "local-test-node"), IdentityObservation::Unknown);
    }
}
