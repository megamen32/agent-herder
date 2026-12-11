//! A short launch/wait handoff inside the existing process worker's sandbox.
//!
//! The outer worker owns admission, deadlines, cancellation, child-tree proofs,
//! and the durable receipt. This helper only reports the actual program's spawn
//! error or raw wait status, which a sandbox launcher otherwise flattens.
use super::types::ProcessExit;
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{net::UnixStream, process::ExitStatusExt},
    },
    process::{Command, Stdio},
};

const MAX_HANDOFF_BYTES: usize = 4096;

#[derive(Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
enum Message {
    DeadlineExpired,
    Spawned,
    SpawnFailed {
        errno: Option<i32>,
    },
    Completed {
        exit_code: Option<i32>,
        signal: Option<i32>,
        #[serde(default)]
        descendant_failure: bool,
    },
}

pub(crate) enum Result {
    TimedOut,
    SpawnFailed(Option<i32>),
    Completed(ProcessExit, bool),
}

/// No guest output passes through this channel. Only the trusted helper owns
/// its write endpoint, and the actual program loses it atomically at exec.
pub(crate) struct Observation {
    stream: UnixStream,
    bytes: Vec<u8>,
    eof: bool,
}

impl Observation {
    pub(crate) fn pair() -> io::Result<(Self, UnixStream)> {
        let (reader, writer) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        Ok((
            Self {
                stream: reader,
                bytes: Vec::new(),
                eof: false,
            },
            writer,
        ))
    }

    pub(crate) fn poll(&mut self) -> io::Result<()> {
        if self.eof {
            return Ok(());
        }
        let mut chunk = [0_u8; 512];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    self.eof = true;
                    return Ok(());
                }
                Ok(size) => {
                    if self.bytes.len() + size > MAX_HANDOFF_BYTES {
                        return Err(invalid("isolated launch handoff exceeded its bound"));
                    }
                    self.bytes.extend_from_slice(&chunk[..size]);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
                Err(error) => return Err(error),
            }
        }
    }

    fn finish_bytes(mut self) -> io::Result<Vec<u8>> {
        self.poll()?;
        if !self.eof {
            return Err(invalid("isolated launch handoff did not close"));
        }
        Ok(self.bytes)
    }

    pub(crate) fn finish_probe(self) -> io::Result<()> {
        let bytes = self.finish_bytes()?;
        let messages: Vec<serde_json::Value> = serde_json::Deserializer::from_slice(&bytes)
            .into_iter()
            .collect::<std::result::Result<_, _>>()
            .map_err(|_| invalid("invalid sandbox capability acknowledgement"))?;
        if messages.len() == 2
            && messages[0]["child-pid"].as_u64().is_some_and(|pid| pid > 0)
            && messages[1]["exit-code"].as_i64() == Some(0)
        {
            Ok(())
        } else {
            Err(invalid(
                "sandbox did not acknowledge a successful inner exec",
            ))
        }
    }

    pub(crate) fn finish(self) -> io::Result<Result> {
        let bytes = self.finish_bytes()?;
        let mut messages = serde_json::Deserializer::from_slice(&bytes).into_iter::<Message>();
        let first = messages
            .next()
            .transpose()
            .map_err(|_| invalid("invalid isolated launch handoff"))?;
        let result = match first {
            Some(Message::DeadlineExpired) => Result::TimedOut,
            Some(Message::SpawnFailed { errno }) if errno.is_none_or(|value| value > 0) => {
                Result::SpawnFailed(errno)
            }
            Some(Message::Spawned) => match messages.next().transpose() {
                Ok(Some(Message::Completed { exit_code, signal, descendant_failure }))
                    if matches!(
                        (exit_code, signal),
                        (Some(0..=255), None) | (None, Some(1..=127))
                    ) =>
                {
                    Result::Completed(ProcessExit { exit_code, signal }, descendant_failure)
                }
                _ => return Err(invalid("isolated command outcome requires reconciliation")),
            },
            _ => return Err(invalid("isolated command launch requires reconciliation")),
        };
        if messages.next().is_some() {
            return Err(invalid("unexpected isolated launch handoff data"));
        }
        Ok(result)
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn send(stream: &mut UnixStream, message: Message) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(&message).map_err(io::Error::other)?;
    bytes.push(b'\n');
    stream.write_all(&bytes)
}

/// Internal mode of herder_process_worker. It opens no store, reads no profile,
/// and cannot admit work. Its lifetime is owned by the outer existing worker.
pub fn run(status_fd: OwnedFd, argv: Vec<OsString>, deadline_unix_ms: Option<u64>) -> io::Result<()> {
    let raw_fd = status_fd.as_raw_fd();
    if raw_fd < 3 || argv.is_empty() || unsafe { libc::geteuid() } == 0 {
        return Err(invalid("invalid isolated launch helper invocation"));
    }
    #[cfg(target_os = "linux")]
    if unsafe { libc::getpid() } != 1 {
        return Err(invalid("isolated helper requires its own PID namespace"));
    }
    // The guest must not reopen this process's status endpoint through procfs,
    // ptrace, or process_vm_writev. It does not inherit the endpoint at exec.
    #[cfg(target_os = "linux")]
    unsafe {
        if libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0
            || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    let flags = unsafe { libc::fcntl(raw_fd, libc::F_GETFD) };
    if flags < 0 || unsafe { libc::fcntl(raw_fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // The descriptor is supplied by our own outer worker. Reject another fd
    // type before assuming ownership, including accidental stdio/file handles.
    let mut socket_type: libc::c_int = 0;
    let mut length = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            raw_fd,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&mut socket_type as *mut libc::c_int).cast(),
            &mut length,
        )
    } != 0
        || socket_type != libc::SOCK_STREAM
    {
        return Err(invalid(
            "isolated launch requires its private status socket",
        ));
    }
    let mut status = UnixStream::from(status_fd);
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    let now = super::unix_millis()?;
    if deadline_unix_ms.is_some_and(|deadline| now >= deadline) {
        return send(&mut status, Message::DeadlineExpired);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            send(
                &mut status,
                Message::SpawnFailed {
                    errno: error.raw_os_error(),
                },
            )?;
            return Ok(());
        }
    };
    send(&mut status, Message::Spawned)?;
    let result = child.wait()?;
    // Namespace PID 1 adopts every orphan. Exiting after only the root wait
    // would cause the kernel to kill a successful command's background work.
    // The existing outer supervisor still owns cancellation and the deadline.
    let mut descendant_failure = false;
    loop {
        let mut child_status = 0;
        let waited = unsafe { libc::waitpid(-1, &mut child_status, 0) };
        if waited > 0 {
            descendant_failure |= !(libc::WIFEXITED(child_status) && libc::WEXITSTATUS(child_status) == 0);
            continue;
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::ECHILD) => break,
            Some(libc::EINTR) => continue,
            _ => return Err(error),
        }
    }
    send(
        &mut status,
        Message::Completed {
            exit_code: result.code(),
            signal: result.signal(),
            descendant_failure,
        },
    )
}

pub(crate) fn inherit_status(command: &mut Command, writer: UnixStream) {
    use std::os::unix::process::CommandExt;
    unsafe {
        command.pre_exec(move || {
            // Owning writer in the closure keeps it alive until spawn. All
            // other descriptors keep CLOEXEC; there is no blanket fd preserve.
            let fd = writer.as_raw_fd();
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}
