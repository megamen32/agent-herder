use crate::application::browser_chat_parent::parse_tool_response;
use crate::application::completion::ParentSinkError;
use serde_json::{Value, json};
#[cfg(not(unix))]
use std::io::Write;
use std::{
    io::{BufRead, BufReader},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use crate::application::browser_chat_parent::BrowserMcp;
use super::stdio_diag::Trace;

pub(super) const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Pauses before the second and third try of starting the bridge child. A child that does not
/// answer `initialize` right after a bezbrowser upgrade or under load usually does a moment later.
pub(super) const START_BACKOFF_MS: [u64; 2] = [500, 1_500];

/// Start with fail-open retries: only `browser_chat_unreachable` is retried, anything else is final.
pub(super) fn start_with_retry<T>(
    mut start: impl FnMut() -> Result<T, ParentSinkError>,
    mut pause: impl FnMut(u64),
) -> Result<T, ParentSinkError> {
    let mut delays = START_BACKOFF_MS.iter();
    loop {
        match start() {
            Err(error) if error.code == "browser_chat_unreachable" => match delays.next() {
                Some(ms) => pause(*ms),
                None => return Err(error),
            },
            other => return other,
        }
    }
}

#[test]
fn only_an_unreachable_bridge_is_retried_with_a_growing_pause() {
    for (failures, code, expected_calls, expected_pauses, ok) in [
        (0, "browser_chat_unreachable", 1, vec![], true),
        (1, "browser_chat_unreachable", 2, vec![500], true),
        (2, "browser_chat_unreachable", 3, vec![500, 1_500], true),
        (3, "browser_chat_unreachable", 3, vec![500, 1_500], false),
        (1, "browser_chat_timeout", 1, vec![], false),
    ] {
        let (mut calls, mut pauses) = (0, Vec::new());
        let result = start_with_retry(
            || {
                calls += 1;
                if calls <= failures { Err(ParentSinkError::unknown(code)) } else { Ok(calls) }
            },
            |ms| pauses.push(ms),
        );
        assert_eq!((result.is_ok(), calls, pauses), (ok, expected_calls, expected_pauses), "{failures} {code}");
    }
}

/// Keep the wire length before parsing, without serializing the payload again.
pub(super) struct ReceivedFrame {
    pub value: Value,
    pub bytes: usize,
}

impl ReceivedFrame {
    pub(super) fn decode(line: &str) -> Option<Self> {
        Some(Self { value: serde_json::from_str(line).ok()?, bytes: line.len() })
    }
}

pub(super) struct StdioSession {
    stdin: ChildStdin,
    responses: mpsc::Receiver<ReceivedFrame>,
    child: Child,
    next_id: u64,
    eof: Arc<AtomicBool>,
}

impl Drop for StdioSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Which client a call goes through. A client serves one call at a time, so a receipt loop that
/// polls for minutes would otherwise queue the quick listings and status reads behind it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lane {
    Quick,
    Main,
}

/// Listings and status reads are quick; everything that touches a page (evaluate, CDP, claims,
/// sends, long polls) stays on the main client.
pub(super) fn lane(tool: &str, args: &Value) -> Lane {
    match (tool, args["action"].as_str()) {
        ("browser_tabs", Some("list")) | ("browser_status", _) | ("browser_profiles", _) => Lane::Quick,
        _ => Lane::Main,
    }
}

#[test]
fn only_listings_and_status_reads_take_the_quick_lane() {
    for (tool, args, expected) in [
        ("browser_tabs", json!({"action": "list"}), Lane::Quick),
        ("browser_status", json!({}), Lane::Quick),
        ("browser_profiles", json!({"action": "list"}), Lane::Quick),
        ("browser_tabs", json!({"action": "create"}), Lane::Main),
        ("browser_tabs", json!({"action": "close"}), Lane::Main),
        ("browser_cdp", json!({"method": "Runtime.evaluate"}), Lane::Main),
        ("browser_evaluate", json!({}), Lane::Main),
        ("browser_events", json!({"waitMs": 3000}), Lane::Main),
        ("browser_tab_claim", json!({}), Lane::Main),
    ] {
        assert_eq!(lane(tool, &args), expected, "{tool} {args}");
    }
}

pub(crate) struct PersistentStdioBrowserMcp {
    command: Vec<String>,
    client_id: String,
    pub(super) session: Mutex<Option<StdioSession>>,
    quick: Mutex<Option<StdioSession>>,
}

impl PersistentStdioBrowserMcp {
    pub(super) fn new(command: Vec<String>, client_id: String) -> Self {
        Self {
            command,
            client_id,
            session: Mutex::new(None),
            quick: Mutex::new(None),
        }
    }

    fn start(&self, lane: Lane) -> Result<StdioSession, ParentSinkError> {
        let client_id = match lane {
            Lane::Main => self.client_id.clone(),
            Lane::Quick => format!("{}-quick", self.client_id),
        };
        let (program, rest) = self
            .command
            .split_first()
            .ok_or(ParentSinkError::unknown("browser_chat_unreachable"))?;
        let mut child = Command::new(program)
            .args(rest)
            .args(["--client-id", &client_id])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| ParentSinkError::unknown("browser_chat_unreachable"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| ParentSinkError::unknown("browser_chat_unreachable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ParentSinkError::unknown("browser_chat_unreachable"))?;
        let (send, receive) = mpsc::channel();
        let eof = Arc::new(AtomicBool::new(false));
        let reader_eof = eof.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let Some(frame) = ReceivedFrame::decode(&line) else {
                    continue;
                };
                if send.send(frame).is_err() {
                    break;
                }
            }
            reader_eof.store(true, Ordering::Release);
        });
        let mut session = StdioSession {
            stdin,
            responses: receive,
            child,
            next_id: 2,
            eof,
        };
        let deadline = Instant::now() + CALL_TIMEOUT;
        write_json(
            &mut session.stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "herder", "version": env!("CARGO_PKG_VERSION")}
                }
            }),
            deadline,
        )?;
        let response = receive_response(&session.responses, 1, deadline, &mut None)?;
        if response.get("error").is_some() || response.get("result").is_none() {
            return Err(ParentSinkError::unknown("browser_chat_unreachable"));
        }
        write_json(
            &mut session.stdin,
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            deadline,
        )?;
        Ok(session)
    }
}

impl BrowserMcp for PersistentStdioBrowserMcp {
    fn supports_parallel_calls(&self) -> bool {
        // A tools/call holds the persistent session mutex until its response.
        // Optional long polls must not delay native status or STOP on it.
        false
    }

    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        let lane = lane(tool, &args);
        let started = Instant::now();
        let mut trace = Trace::new(tool, if lane == Lane::Quick { "quick" } else { "main" });
        let slot = if lane == Lane::Quick { &self.quick } else { &self.session };
        let locked = slot.lock();
        trace.timing.queue_ms = started.elapsed().as_millis();
        let mut guard = locked.map_err(|_| ParentSinkError::unknown("browser_chat_unreachable"))?;
        let startup = Instant::now();
        if guard
            .as_ref()
            .is_some_and(|session| session.eof.load(Ordering::Acquire))
        {
            guard.take();
        }
        if guard.is_none() {
            let opened = start_with_retry(|| self.start(lane), |ms| std::thread::sleep(Duration::from_millis(ms)));
            trace.timing.startup_ms = startup.elapsed().as_millis();
            *guard = Some(opened?);
        }
        trace.timing.startup_ms = startup.elapsed().as_millis();
        trace.wire_started = Some(Instant::now());
        let session = guard.as_mut().expect("session initialized");
        let id = session.next_id;
        session.next_id = session
            .next_id
            .checked_add(1)
            .ok_or(ParentSinkError::unknown("browser_chat_unreachable"))?;
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": tool, "arguments": args}
        });
        let deadline = Instant::now() + CALL_TIMEOUT;
        if write_json(&mut session.stdin, &request, deadline).is_err() {
            guard.take();
            return Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
        }
        let response = match receive_response(&session.responses, id, deadline, &mut trace.timing.max_reply_bytes) {
            Ok(response) => response,
            Err(error) => {
                guard.take();
                return Err(error);
            }
        };
        let result = resolve_stdio_task(session, response, deadline, &mut trace.timing.max_reply_bytes);
        if result.as_ref().is_err_and(should_drop_stdio_session) {
            guard.take();
        }
        trace.timing.ok = result.is_ok();
        result
    }
}

pub(super) fn should_drop_stdio_session(error: &ParentSinkError) -> bool {
    error.code == "browser_chat_transport_unknown"
}

pub(super) fn resolve_stdio_task(
    session: &mut StdioSession,
    response: Value,
    deadline: Instant,
    max_reply_bytes: &mut Option<usize>,
) -> Result<Value, ParentSinkError> {
    let Some(task_id) = response["result"]["taskId"].as_str() else {
        return parse_tool_response(&response.to_string());
    };
    loop {
        if Instant::now() >= deadline {
            return Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
        }
        std::thread::sleep(Duration::from_millis(100));
        let id = session.next_id;
        session.next_id = session
            .next_id
            .checked_add(1)
            .ok_or(ParentSinkError::unknown("browser_chat_unreachable"))?;
        write_json(
            &mut session.stdin,
            &json!({"jsonrpc":"2.0","id":id,"method":"tasks/get","params":{"taskId":task_id}}),
            deadline,
        )?;
        let poll = receive_response(&session.responses, id, deadline, max_reply_bytes)?;
        if poll.get("error").is_some() {
            return parse_tool_response(&poll.to_string());
        }
        match poll["result"]["status"].as_str() {
            Some("completed") => {
                let result = poll["result"]["result"].clone();
                return parse_tool_response(
                    &json!({"jsonrpc":"2.0","id":id,"result":result}).to_string(),
                );
            }
            Some("failed" | "cancelled") => {
                return Err(ParentSinkError::unknown("browser_chat_tool_error"));
            }
            _ => {}
        }
    }
}

pub(super) fn write_json(
    stdin: &mut ChildStdin,
    value: &Value,
    deadline: Instant,
) -> Result<(), ParentSinkError> {
    let bytes = format!("{value}\n").into_bytes();
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let fd = stdin.as_raw_fd();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
        }
        let mut offset = 0;
        let result = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
            }
            let timeout = remaining.as_millis().min(i32::MAX as u128) as i32;
            let mut poll = libc::pollfd {
                fd,
                events: libc::POLLOUT,
                revents: 0,
            };
            let polled = unsafe { libc::poll(&mut poll, 1, timeout) };
            if polled == 0 {
                break Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
            }
            if polled < 0 {
                if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                break Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
            }
            if poll.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                break Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
            }
            let written =
                unsafe { libc::write(fd, bytes[offset..].as_ptr().cast(), bytes.len() - offset) };
            if written > 0 {
                offset += written as usize;
                if offset == bytes.len() {
                    break Ok(());
                }
            } else if written < 0 {
                let error = std::io::Error::last_os_error();
                if matches!(error.raw_os_error(), Some(errno) if errno == libc::EAGAIN || errno == libc::EWOULDBLOCK)
                {
                    continue;
                }
                break Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
            } else {
                break Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
            }
        };
        let _ = unsafe { libc::fcntl(fd, libc::F_SETFL, flags) };
        result
    }
    #[cfg(not(unix))]
    {
        let _ = deadline;
        stdin
            .write_all(&bytes)
            .and_then(|_| stdin.flush())
            .map_err(|_| ParentSinkError::unknown("browser_chat_transport_unknown"))
    }
}

pub(super) fn receive_response(
    responses: &mpsc::Receiver<ReceivedFrame>,
    expected_id: u64,
    deadline: Instant,
    max_reply_bytes: &mut Option<usize>,
) -> Result<Value, ParentSinkError> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
        }
        let frame = responses
            .recv_timeout(remaining)
            .map_err(|_| ParentSinkError::unknown("browser_chat_transport_unknown"))?;
        *max_reply_bytes = Some(max_reply_bytes.map_or(frame.bytes, |n| n.max(frame.bytes)));
        if frame.value["id"].as_u64() == Some(expected_id) {
            return Ok(frame.value);
        }
    }
}
