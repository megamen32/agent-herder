//! Native bounded write to a privately owned Windows overlapped byte pipe.
//! No anonymous blocking pipe fallback, network listener or child launch.
//! A timeout is not proof of non-delivery: poison the stream, cancel exactly
//! its pending operation, and retain kernel-owned memory until completion.
//! Native standalone witness: rustc --edition 2024 --test windows_pipe.rs.
#![cfg(windows)]

use std::{
    ffi::c_void, io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::null_mut, thread, time::Instant,
};
type Handle = *mut c_void;
const ERROR_IO_PENDING: i32 = 997;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 258;
const WAIT_FAILED: u32 = u32::MAX;
const INFINITE: u32 = u32::MAX;
const CHUNK: usize = 64 * 1024;

#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    event: Handle,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateEventW(attributes: *const c_void, manual_reset: i32, initial: i32,
        name: *const u16) -> Handle;
    fn WriteFile(file: Handle, buffer: *const c_void, len: u32, written: *mut u32,
        overlapped: *mut Overlapped) -> i32;
    fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
    fn GetOverlappedResult(file: Handle, overlapped: *mut Overlapped,
        written: *mut u32, wait: i32) -> i32;
    fn CancelIoEx(file: Handle, overlapped: *mut Overlapped) -> i32;
}

fn timeout() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "Codex Windows pipe write deadline; outcome may be unknown")
}

fn wait_millis(deadline: Instant) -> Option<u32> {
    let remaining = deadline.checked_duration_since(Instant::now())?;
    if remaining.is_zero() { return None; }
    Some(remaining.as_millis().saturating_add(1).min(u128::from(INFINITE - 1)) as u32)
}

struct Pending {
    pipe: OwnedHandle,
    event: OwnedHandle,
    ov: Overlapped,
    bytes: Box<[u8]>,
}

impl Pending {
    fn new(pipe: OwnedHandle, bytes: &[u8]) -> io::Result<Box<Self>> {
        let raw = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if raw.is_null() { return Err(io::Error::last_os_error()); }
        let event = unsafe { OwnedHandle::from_raw_handle(raw) };
        Ok(Box::new(Self {
            pipe, event,
            ov: Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event: raw },
            bytes: bytes.to_vec().into_boxed_slice(),
        }))
    }

    fn result(&mut self) -> io::Result<usize> {
        let mut written = 0;
        let ok = unsafe { GetOverlappedResult(self.pipe.as_raw_handle(), &mut self.ov, &mut written, 0) };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(written as usize) }
    }
}

/// Cancellation only requests completion. Do not drop/free a buffer or
/// OVERLAPPED pointer until its own event signals. Keep the whole allocation
/// (including exact handle and event) alive while the caller returns bounded.
/// On an exceptional thread-launch or kernel-wait failure deliberately
/// quarantine rather than free memory that might still be in use by the OS.
fn quarantine(mut pending: Box<Pending>) {
    unsafe { CancelIoEx(pending.pipe.as_raw_handle(), &mut pending.ov) };
    if unsafe { WaitForSingleObject(pending.event.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
        let _ = pending.result();
        return;
    }
    let raw = Box::into_raw(pending) as usize;
    let _ = thread::Builder::new().name("codex-win-pipe-cancel".into()).spawn(move || {
        // SAFETY: this worker alone receives the stable allocation pointer.
        // On failed spawn the allocation is intentionally never reclaimed.
        let mut pending = unsafe { Box::from_raw(raw as *mut Pending) };
        if unsafe { WaitForSingleObject(pending.event.as_raw_handle(), INFINITE) } == WAIT_OBJECT_0 {
            let _ = pending.result();
        } else {
            // Cannot establish completion; never free kernel-owned memory.
            std::mem::forget(pending);
        }
    });
}

pub(crate) struct PipeWriter { pipe: Option<OwnedHandle> }
impl PipeWriter {
    /// SAFETY: caller provides the sole owned write end of an authenticated
    /// private byte pipe created in FILE_FLAG_OVERLAPPED mode, with no pending
    /// I/O. This is not a constructor from an arbitrary path or ChildStdin.
    pub(crate) unsafe fn from_owned_overlapped_pipe(pipe: OwnedHandle) -> Self {
        Self { pipe: Some(pipe) }
    }

    pub(crate) fn write_before_deadline(&mut self, mut bytes: &[u8], deadline: Instant) -> io::Result<()> {
        if self.pipe.is_none() {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "Codex Windows pipe is poisoned"));
        }
        while !bytes.is_empty() {
            if wait_millis(deadline).is_none() {
                self.pipe.take();
                return Err(timeout());
            }
            let len = bytes.len().min(CHUNK);
            let mut pending = Pending::new(self.pipe.take().unwrap(), &bytes[..len])?;
            if wait_millis(deadline).is_none() {
                return Err(timeout());
            }
            // No borrow of caller data remains after an asynchronous call.
            // pending is boxed and both buffer and OVERLAPPED stay stable.
            let started = unsafe { WriteFile(pending.pipe.as_raw_handle(),
                pending.bytes.as_ptr().cast(), len as u32, null_mut(), &mut pending.ov) };
            if started == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_IO_PENDING) { return Err(error); }
            }

            // Even immediate completion is verified by the exact event.
            let wait = wait_millis(deadline).unwrap_or(0);
            match unsafe { WaitForSingleObject(pending.event.as_raw_handle(), wait) } {
                WAIT_OBJECT_0 => {
                    let written = pending.result()?;
                    if written == 0 || written > len {
                        return Err(io::Error::new(io::ErrorKind::WriteZero, "invalid Codex pipe write length"));
                    }
                    self.pipe = Some(pending.pipe);
                    bytes = &bytes[written..];
                }
                WAIT_TIMEOUT => {
                    quarantine(pending);
                    return Err(timeout());
                }
                WAIT_FAILED => {
                    let error = io::Error::last_os_error();
                    quarantine(pending);
                    return Err(error);
                }
                _ => {
                    quarantine(pending);
                    return Err(io::Error::other("unexpected Codex pipe wait result"));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::File, io::Read, ptr::null, time::Duration};

    const INVALID_HANDLE: Handle = (-1isize) as Handle;
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const PIPE_ACCESS_OUTBOUND: u32 = 2;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 8;
    const GENERIC_READ: u32 = 0x8000_0000;
    const OPEN_EXISTING: u32 = 3;
    const ERROR_PIPE_CONNECTED: i32 = 535;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateNamedPipeW(name: *const u16, open_mode: u32, pipe_mode: u32,
            max_instances: u32, output_size: u32, input_size: u32, default_timeout: u32,
            attributes: *const c_void) -> Handle;
        fn CreateFileW(name: *const u16, access: u32, share: u32, attr: *const c_void,
            creation: u32, flags: u32, template: Handle) -> Handle;
        fn ConnectNamedPipe(pipe: Handle, overlapped: *mut Overlapped) -> i32;
        fn GetNamedPipeClientProcessId(pipe: Handle, pid: *mut u32) -> i32;
    }
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(algorithm: Handle, bytes: *mut u8, size: u32, flags: u32) -> i32;
    }

    fn pair() -> (PipeWriter, File) {
        // Disposable local pair; no public name, no sensitive data. First
        // instance and same-process client PID checked before writing. A
        // production launcher must additionally supply owner-private DACL.
        let mut nonce = [0u8; 16];
        assert_eq!(unsafe { BCryptGenRandom(null_mut(), nonce.as_mut_ptr(), 16, 2) }, 0);
        let suffix: String = nonce.iter().map(|n| format!("{n:02x}")).collect();
        let name: Vec<_> = format!(r"\\.\pipe\herder-codex-fixture-{suffix}")
            .encode_utf16().chain([0]).collect();
        let server = unsafe { CreateNamedPipeW(name.as_ptr(),
            PIPE_ACCESS_OUTBOUND | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS, 1, 4096, 0, 0, null()) };
        assert_ne!(server, INVALID_HANDLE);
        let server = unsafe { OwnedHandle::from_raw_handle(server) };
        let client = unsafe { CreateFileW(name.as_ptr(), GENERIC_READ, 0, null(),
            OPEN_EXISTING, 0, null_mut()) };
        assert_ne!(client, INVALID_HANDLE);
        let client = unsafe { OwnedHandle::from_raw_handle(client) };
        // Client connected before ConnectNamedPipe; the normal result is
        // ERROR_PIPE_CONNECTED. Retain all overlapped memory if unexpected
        // asynchronous completion is pending.
        let mut connect = Pending::new(server, &[]).unwrap();
        let connected = unsafe { ConnectNamedPipe(connect.pipe.as_raw_handle(), &mut connect.ov) };
        if connected == 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(ERROR_PIPE_CONNECTED) {
                if e.raw_os_error() == Some(ERROR_IO_PENDING) { quarantine(connect); }
                panic!("fixture client connection failed: {e}");
            }
        }
        let mut pid = 0;
        assert_ne!(unsafe { GetNamedPipeClientProcessId(connect.pipe.as_raw_handle(), &mut pid) }, 0);
        assert_eq!(pid, std::process::id());
        let writer = unsafe { PipeWriter::from_owned_overlapped_pipe(connect.pipe) };
        (writer, File::from(client))
    }

    #[test]
    fn exact_write_and_peer_read() {
        let (mut writer, mut reader) = pair();
        writer.write_before_deadline(b"native-read\n", Instant::now()+Duration::from_secs(2)).unwrap();
        let mut received = [0;12];
        reader.read_exact(&mut received).unwrap();
        assert_eq!(&received, b"native-read\n");
    }

    #[test]
    fn backpressure_deadline_poison_and_no_replay() {
        let (mut writer, reader) = pair(); // keep peer open, never drain
        let now = Instant::now();
        let error = writer.write_before_deadline(&vec![1; 4*1024*1024],
            now+Duration::from_millis(100)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(now.elapsed() < Duration::from_secs(3));
        assert_eq!(writer.write_before_deadline(b"must-not-replay",Instant::now()+Duration::from_secs(1))
            .unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        drop(reader);
    }

    #[test]
    fn already_expired_and_broken_peer_never_report_success() {
        let (mut writer, _reader) = pair();
        assert_eq!(writer.write_before_deadline(b"expired", Instant::now()).unwrap_err().kind(),
            io::ErrorKind::TimedOut);
        let (mut writer, reader) = pair();
        drop(reader);
        assert!(writer.write_before_deadline(b"closed",Instant::now()+Duration::from_secs(1)).is_err());
    }
}
