//! Own one Codex app-server client process for one explicitly addressed instance.
//!
//! `CODEX_HOME` and `cwd` come from the selected instance. This module never
//! falls back to the operator's Codex profile or to another instance.

use std::{
    env,
    ffi::OsString,
    fs, io,
    io::{BufRead, BufReader, Write},
    path::{Component, Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::os::{
    fd::OwnedFd,
    unix::{fs::{FileTypeExt, MetadataExt}, net::{SocketAddr, UnixStream}},
};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc as async_mpsc;
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};

mod methods;
mod socket;
#[cfg(unix)]
mod transport;
#[cfg(windows)]
mod windows_pipe;
#[cfg(all(windows,test,feature="owned-stdio-proof"))]
#[path = "../../process/windows/job.rs"]
mod windows_job;
#[cfg(all(windows,test,feature="owned-stdio-proof"))]
mod windows_owned_rpc;

#[cfg(all(windows,test,feature="owned-stdio-proof"))]
type ConnectionChild = windows_owned_rpc::FixtureChild;
#[cfg(not(all(windows,test,feature="owned-stdio-proof")))]
type ConnectionChild = Child;
mod user_input;
#[cfg(test)]
pub(super) mod test_fixture;
#[cfg(all(test, unix))]
mod tests;
use socket::*;
#[cfg(unix)]
use transport::*;

const PROXY_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexInstance {
    pub instance_id: String,
    pub executable: PathBuf,
    pub code_home: PathBuf,
    pub cwd: PathBuf,
    /// An explicit shared socket from the trusted profile, if configured.
    pub socket_path: Option<PathBuf>,
}

#[derive(Debug)]
pub enum OpenError {
    EmptyInstanceId,
    ExecutableNotAbsolute(PathBuf),
    DirectoryNotAbsolute { name: &'static str, path: PathBuf },
    DirectoryUnavailable { name: &'static str, path: PathBuf },
    Socket { path: PathBuf, source: io::Error },
    Proxy(io::Error),
    Spawn(io::Error),
    PipeUnavailable(&'static str),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyInstanceId => write!(f, "Codex instance ID is empty"),
            Self::ExecutableNotAbsolute(path) => {
                write!(
                    f,
                    "Codex executable path must be absolute: {}",
                    path.display()
                )
            }
            Self::DirectoryNotAbsolute { name, path } => {
                write!(f, "Codex {name} path must be absolute: {}", path.display())
            }
            Self::DirectoryUnavailable { name, path } => {
                write!(
                    f,
                    "Codex {name} directory is unavailable: {}",
                    path.display()
                )
            }
            Self::Socket { path, source } => {
                write!(f, "invalid Codex app-server socket {path:?}: {source}")
            }
            Self::Proxy(error) => write!(f, "Codex app-server proxy failed: {error}"),
            Self::Spawn(error) => write!(f, "could not start Codex app-server: {error}"),
            Self::PipeUnavailable(name) => write!(f, "Codex app-server {name} pipe unavailable"),
        }
    }
}

impl std::error::Error for OpenError {}

#[derive(Debug)]
pub enum RpcError {
    NotRunning,
    RequestIdExhausted,
    Process(io::Error),
    Disconnected {
        request_id: u64,
    },
    Read {
        request_id: u64,
        source: io::Error,
    },
    Encode(serde_json::Error),
    /// A write can fail after some bytes reached the child. Never replay it.
    Write {
        request_id: u64,
        source: io::Error,
    },
    /// A one-way notification write can be partial; do not replay blindly.
    NotificationWrite {
        method: String,
        source: io::Error,
    },
    MalformedResponse {
        request_id: u64,
        reason: String,
    },
    /// The request was sent, but no matching response arrived before the deadline.
    Timeout {
        request_id: u64,
    },
    Remote {
        request_id: u64,
        code: Option<i64>,
        message: String,
    },
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRunning => write!(f, "Codex app-server is not running; request was not sent"),
            Self::RequestIdExhausted => write!(f, "Codex app-server request ID sequence exhausted"),
            Self::Process(error) => write!(f, "Codex app-server process check failed: {error}"),
            Self::Disconnected { request_id } => write!(
                f,
                "Codex app-server disconnected after request {request_id}; outcome may be unknown"
            ),
            Self::Read { request_id, source } => write!(
                f,
                "could not read response for Codex request {request_id}; outcome may be unknown: {source}"
            ),
            Self::Encode(error) => write!(f, "could not encode Codex app-server request: {error}"),
            Self::Write { request_id, source } => write!(
                f,
                "could not finish writing Codex request {request_id}; outcome may be unknown: {source}"
            ),
            Self::NotificationWrite { method, source } => write!(
                f,
                "could not finish writing Codex notification {method}; outcome may be unknown: {source}"
            ),
            Self::MalformedResponse { request_id, reason } => write!(
                f,
                "malformed response for Codex request {request_id}; outcome may be unknown: {reason}"
            ),
            Self::Timeout { request_id } => write!(
                f,
                "Codex app-server request {request_id} timed out; outcome may be unknown"
            ),
            Self::Remote {
                request_id,
                code,
                message,
            } => write!(
                f,
                "Codex app-server RPC error for request {request_id}, code {code:?}: {message}"
            ),
        }
    }
}

impl std::error::Error for RpcError {}

/// One process, its request-ID sequence, reader, and unsolicited events.
pub struct CodexConnection {
    instance_id: String,
    code_home: PathBuf,
    child: ConnectionChild,
    outgoing: Option<Outgoing>,
    incoming: Receiver<Result<Value, IncomingError>>,
    next_request_id: u64,
    notifications: Vec<Value>,
    user_input: user_input::Inbox,
}

enum Outgoing {
    #[cfg(unix)]
    Stdio(ChildStdin),
    #[cfg(unix)]
    Proxy(async_mpsc::Sender<ProxyWrite>),
    // Native bounded Windows IO, not constructed until the owned JobObject
    // launcher supplies authenticated overlapped stdio handles.
    #[cfg(windows)]
    WindowsPipe(windows_pipe::PipeWriter),
}

#[cfg(unix)]
struct ProxyWrite {
    text: String,
    deadline: Instant,
    done: mpsc::Sender<io::Result<()>>,
}

impl Outgoing {
    fn send(&mut self, mut text: String, deadline: Option<Instant>) -> io::Result<()> {
        match self {
            #[cfg(unix)]
            Self::Stdio(stdin) => {
                text.push('\n');
                match deadline {
                    Some(deadline) => write_before_deadline(stdin, text.as_bytes(), deadline),
                    None => stdin
                        .write_all(text.as_bytes())
                        .and_then(|()| stdin.flush()),
                }
            }
            #[cfg(unix)]
            Self::Proxy(sender) => {
                let deadline = deadline.unwrap_or_else(|| Instant::now() + PROXY_TIMEOUT);
                if deadline <= Instant::now() {
                    return Err(proxy_timeout());
                }
                let (done, written) = mpsc::channel();
                sender
                    .try_send(ProxyWrite {
                        text,
                        deadline,
                        done,
                    })
                    .map_err(|_| proxy_disconnected())?;
                wait_for_proxy(written, deadline)
            }
            #[cfg(windows)]
            Self::WindowsPipe(writer) => {
                text.push('\n');
                writer.write_before_deadline(text.as_bytes(),
                    deadline.unwrap_or_else(|| Instant::now() + PROXY_TIMEOUT))
            }
        }
    }
}

enum IncomingError {
    Disconnected,
    Read(io::Error),
    Malformed(String),
}

enum RpcDecision {
    Complete(Result<Value, RpcError>),
    TransportLost(RpcError),
    Notification(Value),
    Discard,
}

/// Classify an already observed receive result. Transport mutation, deadlines,
/// buffering, and the single request write remain in CodexConnection::request.
fn classify_rpc_completion(
    request_id: u64,
    completion: Result<Result<Value, IncomingError>, RecvTimeoutError>,
) -> RpcDecision {
    let response = match completion {
        Ok(Ok(response)) => response,
        Ok(Err(IncomingError::Disconnected)) | Err(RecvTimeoutError::Disconnected) => {
            return RpcDecision::TransportLost(RpcError::Disconnected { request_id });
        }
        Ok(Err(IncomingError::Read(source))) => {
            return RpcDecision::TransportLost(RpcError::Read { request_id, source });
        }
        Ok(Err(IncomingError::Malformed(reason))) => {
            return RpcDecision::Complete(Err(RpcError::MalformedResponse { request_id, reason }));
        }
        Err(RecvTimeoutError::Timeout) => {
            return RpcDecision::Complete(Err(RpcError::Timeout { request_id }));
        }
    };
    // Server-initiated methods have an independent request ID namespace.
    // A genuine question with the same numeric id is not our RPC response.
    if response.get("method").and_then(Value::as_str).is_some()
        && response.get("result").is_none() && response.get("error").is_none()
    {
        return RpcDecision::Notification(response);
    }
    if response.get("id") == Some(&json!(request_id)) {
        if let Some(error) = response.get("error") {
            return RpcDecision::Complete(Err(RpcError::Remote {
                request_id,
                code: error.get("code").and_then(Value::as_i64),
                message: error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unspecified RPC error")
                    .to_owned(),
            }));
        }
        return RpcDecision::Complete(response.get("result").cloned().ok_or_else(|| {
            RpcError::MalformedResponse {
                request_id,
                reason: "missing result".into(),
            }
        }));
    }
    if response.get("method").and_then(Value::as_str).is_some() {
        RpcDecision::Notification(response)
    } else {
        RpcDecision::Discard
    }
}

fn is_settings_event(value: &Value, thread: &str) -> bool {
    value["method"] == "thread/settings/updated" && value["params"]["threadId"] == thread
}

