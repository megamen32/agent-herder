//! Instance-bound AHAP v0.1 JSON-RPC over stdio.
//! Mutations are never retried: a write, timeout or disconnect can leave an
//! unknown outcome. Transport errors are not evidence of native non-admission.
mod call_budget;
mod env;
mod read_failure;
mod shutdown;
mod side;
pub use read_failure::ReadFailure;
use read_failure::safe_read;
use side::Side;
#[path = "ahap_decide.rs"]
mod decide;
pub(crate) mod tab_limit;
use crate::domain::adapter::BrowserSendDiagnostic;
use decide::{
    browser_send_unconfirmed, codex_create_quota_not_submitted, not_submitted_reason,
    should_restart,
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Condvar, Mutex,
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};
const MAX_FRAME: u64 = 4 * 1024 * 1024;
#[derive(Debug)]
pub enum AhapError {
    Read(ReadFailure),
    InvalidConfig,
    Unavailable,
    Unsupported,
    BeforeSend,
    OutcomeUnknown,
    Remote,
    /// The runner proved in error.data that nothing was admitted; the reason is bounded text.
    NotSubmitted(String),
    BrowserSendUnconfirmed(BrowserSendDiagnostic),
    ChatGptTabLimit(String),
    CodexCreateQuotaNotSubmitted,
    CodexInvalidCreateOptions,
    Protocol,
    Initialization {
        phase: &'static str,
        cause: Box<AhapError>,
    },
}
#[derive(Clone, Debug)]
pub struct AhapConfig {
    pub instance_id: String,
    pub harness: String,
    pub executable: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    pub timeout: Duration,
}
#[derive(Debug)]
enum FrameError {
    Io,
    Protocol,
}
struct State {
    child: Child,
    #[cfg(unix)]
    process_group: Option<i32>,
    writer: mpsc::Sender<(Vec<u8>, mpsc::SyncSender<Result<(), ()>>)>,
    rx: Receiver<Result<Value, FrameError>>,
    side: std::sync::Arc<Side>,
    next_id: u64,
    usable: bool,
    transport_closed: bool,
    timeout_reaped: bool,
    init_pending: bool,
    instance: String,
}
pub struct AhapClient {
    config: AhapConfig,
    instance_id: String,
    harness: String,
    methods: HashSet<String>,
    capabilities: Value,
    // The mutex protects a short checkout, never the subprocess RPC itself.
    // Waiters sleep within their own bounded queue deadline.
    state: Mutex<Option<State>>,
    available: Condvar,
    timeout: Duration,
    // Reads that overtake a call in flight (only for a runner that says it can answer them).
    side: Mutex<std::sync::Arc<Side>>,
    concurrent_reads: bool,
}
struct StateLease<'a> {
    client: &'a AhapClient,
    state: Option<State>,
}
impl Drop for StateLease<'_> {
    fn drop(&mut self) {
        // Preserve the old mutex poisoning guarantee on an unexpected unwind:
        // the runner may already have observed an RPC whose outcome is unknown.
        if thread::panicking()
            && let Some(state) = self.state.as_mut()
        {
            state.poison();
        }
        if let Ok(mut slot) = self.client.state.lock() {
            *slot = self.state.take();
            self.client.available.notify_one();
        }
    }
}
impl State {
    /// Do not release the caller's execution guard while our runner can still
    /// issue requests. A request already handed to the native service remains
    /// UNKNOWN even after the runner exits.
    fn poison(&mut self) {
        self.usable = false;
        #[cfg(unix)]
        {
            if let Some(group) = self.process_group.take() {
                // The unreaped leader reserves this PID/PGID until cleanup.
                // Only descendants of this newly spawned adapter are signalled.
                unsafe {
                    libc::kill(-group, libc::SIGKILL);
                }
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
        #[cfg(not(unix))]
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
impl Drop for State {
    fn drop(&mut self) {
        self.poison();
    }
}
fn frames(out: impl Read, tx: mpsc::SyncSender<Result<Value, FrameError>>, side: std::sync::Arc<Side>) {
    let mut r = BufReader::new(out);
    loop {
        let mut line = Vec::new();
        let n = match (&mut r).take(MAX_FRAME + 1).read_until(b'\n', &mut line) {
            Ok(n) => n,
            Err(_) => {
                let _ = tx.send(Err(FrameError::Io));
                return;
            }
        };
        if n == 0 {
            return;
        }
        if n as u64 > MAX_FRAME || line.last() != Some(&b'\n') {
            let _ = tx.send(Err(FrameError::Protocol));
            return;
        }
        let parsed = serde_json::from_slice::<Value>(&line).map_err(|_| FrameError::Protocol);
        if parsed.as_ref().is_ok_and(|frame| side.routes(frame)) {
            continue;
        }
        if tx.send(parsed).is_err() {
            return;
        }
    }
}
fn writes(mut input: ChildStdin, rx: Receiver<(Vec<u8>, mpsc::SyncSender<Result<(), ()>>)>) {
    while let Ok((data, result)) = rx.recv() {
        let written = input
            .write_all(&data)
            .and_then(|_| input.flush())
            .map_err(|_| ());
        let failed = written.is_err();
        let _ = result.send(written);
        if failed {
            break;
        }
    }
}

fn protocol_failure(s: &mut State, method: &str) -> AhapError {
    s.poison();
    if matches!(method, "initialize" | "init") || safe_read(method) {
        AhapError::Protocol
    } else {
        // A malformed reply never proves that a submitted mutation was absent.
        AhapError::OutcomeUnknown
    }
}

fn rpc(
    s: &mut State,
    method: &str,
    params: Value,
    timeout: Duration,
    harness: &str,
) -> Result<Value, AhapError> {
    if timeout.is_zero() {
        return Err(AhapError::BeforeSend);
    }
    let deadline = Instant::now() + timeout;
    if !s.usable {
        return Err(AhapError::Unavailable);
    }
    // Pipe acknowledgement/EOF detects an exited runner. Do not reap it before
    // owned-group cleanup: its reserved PID prevents signalling a reused group.
    let id = s.next_id;
    s.next_id = s.next_id.checked_add(1).ok_or(AhapError::BeforeSend)?;
    let mut data =
        serde_json::to_vec(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .map_err(|_| AhapError::BeforeSend)?;
    data.push(b'\n');
    if data.len() as u64 > MAX_FRAME {
        return Err(AhapError::BeforeSend);
    }
    if Instant::now() >= deadline {
        return Err(AhapError::BeforeSend);
    }
    let (ack, ack_rx) = mpsc::sync_channel(1);
    if s.writer.send((data, ack)).is_err() {
        s.usable = false;
        return Err(AhapError::BeforeSend);
    }
    match ack_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Ok(())) => (),
        Err(mpsc::RecvTimeoutError::Timeout) => return Err(s.rpc_timeout(method)),
        _ => {
            s.transport_closed = true;
            s.poison();
            return Err(AhapError::OutcomeUnknown);
        }
    }
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(s.rpc_timeout(method));
        }
        let frame = match s.rx.recv_timeout(remaining) {
            Ok(Ok(v)) => v,
            Ok(Err(FrameError::Protocol)) => return Err(protocol_failure(s, method)),
            Ok(Err(FrameError::Io)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                s.transport_closed = true;
                s.poison();
                return Err(AhapError::OutcomeUnknown);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => return Err(s.rpc_timeout(method)),
        };
        if frame.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(protocol_failure(s, method));
        }
        if frame.get("id").is_none() && frame.get("method").and_then(Value::as_str) == Some("event")
        {
            continue;
        }
        if frame.get("id").and_then(Value::as_u64) != Some(id) {
            return Err(protocol_failure(s, method));
        }
        let Some(object) = frame.as_object() else {
            return Err(protocol_failure(s, method));
        };
        let has_result = object.contains_key("result");
        let has_error = object.contains_key("error");
        if has_result == has_error {
            return Err(protocol_failure(s, method));
        }
        if has_error {
            let valid = object
                .get("error")
                .and_then(Value::as_object)
                .is_some_and(|e| {
                    e.get("code").and_then(Value::as_i64).is_some()
                        && e.get("message").and_then(Value::as_str).is_some()
                });
            if !valid {
                return Err(protocol_failure(s, method));
            }
            return Err(if safe_read(method) {
                AhapError::Read(ReadFailure::remote_of(&object["error"], method, &read_failure::subject(&s.instance, &params)))
            } else if let Some(reason) = tab_limit::rejected(harness, method, object) {
                AhapError::ChatGptTabLimit(reason)
            } else if object.len() == 3
                && codex_create_quota_not_submitted(harness, method, &object["error"])
            {
                AhapError::CodexCreateQuotaNotSubmitted
            } else if harness == "codex"
                && method == "createSessionWithOptions"
                && object["error"]["code"] == -32602
                && matches!(
                    object["error"]["message"].as_str(),
                    Some("canonical target directory required" | "invalid Codex create settings")
                )
            {
                AhapError::CodexInvalidCreateOptions
            } else if let Some(diagnostic) =
                browser_send_unconfirmed(harness, method, &object["error"])
            {
                AhapError::BrowserSendUnconfirmed(diagnostic)
            } else if let Some(reason) = not_submitted_reason(&object["error"]) {
                AhapError::NotSubmitted(reason)
            } else {
                AhapError::Remote
            });
        }
        return Ok(object["result"].clone());
    }
}
impl AhapClient {
    pub fn open(config: AhapConfig) -> Result<Self, AhapError> {
        Self::open_inner(config, false, None, None)
    }
    /// Verify AHAP metadata immediately, but defer account initialization to
    /// the first supported operation. Intended for browser owner composition.
    pub fn open_lazy_init(config: AhapConfig) -> Result<Self, AhapError> {
        Self::open_inner(config, true, None, None)
    }
    /// Bound startup independently of normal RPCs. Lazy account initialization
    /// remains part of the first operation's ordinary timeout.
    pub fn open_bounded_startup(
        config: AhapConfig,
        lazy_init: bool,
        startup_timeout: Duration,
    ) -> Result<Self, AhapError> {
        Self::open_bounded_startup_holding(config, lazy_init, startup_timeout, None)
    }
    /// As `open_bounded_startup`, and the child inherits `held` across exec and keeps it
    /// for its lifetime. The owner's descriptor closes when this call returns.
    pub fn open_bounded_startup_holding(
        config: AhapConfig,
        lazy_init: bool,
        startup_timeout: Duration,
        held: Option<std::fs::File>,
    ) -> Result<Self, AhapError> {
        if startup_timeout.is_zero() {
            return Err(AhapError::InvalidConfig);
        }
        Self::open_inner(config, lazy_init, Some(startup_timeout), held)
    }
    fn open_inner(
        config: AhapConfig,
        lazy_init: bool,
        startup_timeout: Option<Duration>,
        held: Option<std::fs::File>,
    ) -> Result<Self, AhapError> {
        if config.instance_id.is_empty()
            || config.harness.is_empty()
            || !config.executable.is_absolute()
            || !config.cwd.is_absolute()
            || config.timeout.is_zero()
        {
            return Err(AhapError::InvalidConfig);
        }
        let deadline = Instant::now()
            + startup_timeout
                .unwrap_or(config.timeout)
                .min(config.timeout);
        let mut cmd = Command::new(&config.executable);
        cmd.args(&config.args)
            .current_dir(&config.cwd)
            .env_clear()
            .envs(env::forwarded(&config.env, |name| std::env::var(name).ok()))
            .env("AHAP_VERSION", "0.1")
            .env("AHAP_HARNESS", &config.harness)
            .env("AHAP_ROLE", "adapter")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(held) = held {
            keep_across_exec(&mut cmd, held);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd.spawn().map_err(|e| {
            crate::qlog!("AHAP runner process could not start: {e}");
            AhapError::BeforeSend
        })?;
        let input = child.stdin.take().ok_or(AhapError::BeforeSend)?;
        let out = child.stdout.take().ok_or(AhapError::BeforeSend)?;
        let (tx, rx) = mpsc::sync_channel(32);
        // Side reads and the connection's own call share this queue. It has no bound on purpose: a full one refused a read
        // that merely came at the same moment, and made the connection unusable for a call. Every sender waits for its own
        // acknowledgement within its deadline, so there is at most one entry per waiting caller.
        let (writer, write_rx) = mpsc::channel();
        let side = Side::new(writer.clone(), &config.instance_id);
        let pump_side = side.clone();
        thread::spawn(move || frames(out, tx, pump_side));
        thread::spawn(move || writes(input, write_rx));
        let mut state = State {
            #[cfg(unix)]
            process_group: Some(i32::try_from(child.id()).map_err(|_| AhapError::BeforeSend)?),
            child,
            writer,
            rx,
            side: side.clone(),
            next_id: 1,
            usable: true,
            transport_closed: false,
            timeout_reaped: false,
            init_pending: false,
            instance: config.instance_id.clone(),
        };
        let init = rpc(
            &mut state,
            "initialize",
            json!({"harness":config.harness,"ahapVersion":"0.1"}),
            deadline.saturating_duration_since(Instant::now()),
            &config.harness,
        )
        .map_err(|cause| AhapError::Initialization {
            phase: "initialize",
            cause: Box::new(cause),
        })?;
        if init.get("harness").and_then(Value::as_str) != Some(config.harness.as_str()) {
            return Err(AhapError::Protocol);
        }
        let entries = init
            .pointer("/capabilities/methods")
            .and_then(Value::as_array)
            .ok_or(AhapError::Protocol)?;
        let mut methods = HashSet::new();
        for entry in entries {
            let name = entry
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(AhapError::Protocol)?;
            if !methods.insert(name.to_owned()) {
                return Err(AhapError::Protocol);
            }
        }
        if methods.contains("init") && !lazy_init {
            rpc(
                &mut state,
                "init",
                json!({}),
                deadline.saturating_duration_since(Instant::now()),
                &config.harness,
            )
            .map_err(|cause| AhapError::Initialization {
                phase: "init",
                cause: Box::new(cause),
            })?;
        }
        state.init_pending = lazy_init && methods.contains("init");
        Ok(Self {
            config: config.clone(),
            instance_id: config.instance_id,
            harness: config.harness,
            methods,
            capabilities: init["capabilities"].clone(),
            state: Mutex::new(Some(state)),
            available: Condvar::new(),
            timeout: config.timeout,
            side: Mutex::new(side),
            concurrent_reads: init.pointer("/capabilities/concurrentReads") == Some(&Value::Bool(true)),
        })
    }
    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }
    /// Harness verified against the adapter's AHAP initialize response.
    pub fn harness(&self) -> &str {
        &self.harness
    }
    /// Adapter-advertised initialize capabilities, preserved without inference.
    pub fn capabilities(&self) -> &Value {
        &self.capabilities
    }
    pub fn supports(&self, method: &str) -> bool {
        self.methods.contains(method)
    }
    fn checkout(&self, deadline: Instant) -> Result<StateLease<'_>, AhapError> {
        let slot = self.state.lock().map_err(|_| AhapError::Unavailable)?;
        let (mut slot, _) = self
            .available
            .wait_timeout_while(
                slot,
                deadline.saturating_duration_since(Instant::now()),
                |state| state.is_none(),
            )
            .map_err(|_| AhapError::Unavailable)?;
        if slot.is_none() || Instant::now() >= deadline {
            // This caller has not written anything. The in-flight caller keeps
            // ownership of the runner and its outcome is left untouched.
            return Err(AhapError::BeforeSend);
        }
        Ok(StateLease {
            client: self,
            state: slot.take(),
        })
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value, AhapError> {
        if !self.supports(method) {
            return Err(AhapError::Unsupported);
        }
        if self.concurrent_reads && side::overtakes(method) && self.state.try_lock().is_ok_and(|slot| slot.is_none()) {
            let side = self.side.lock().map_err(|_| AhapError::Unavailable)?.clone();
            return side.read(method, params, self.timeout);
        }
        let started = Instant::now();
        let budget = call_budget::CallBudget::for_method(&self.harness, method, self.timeout);
        let mut lease = self.checkout(started + budget.queue_timeout()).map_err(|e| match e {
            AhapError::BeforeSend if safe_read(method) => {
                AhapError::Read(ReadFailure::QueueTimeout)
            }
            e => e,
        })?;
        let checked_out = Instant::now();
        let deadline = checked_out + budget.preflight_timeout(checked_out.saturating_duration_since(started));
        let s = lease.state.as_mut().expect("checked out AHAP state");
        if !s.usable {
            if !should_restart(s.transport_closed, s.timeout_reaped, method) {
                return Err(AhapError::Unavailable);
            }
            s.timeout_reaped = false;
            let replacement = Self::open_bounded_startup(
                self.config.clone(),
                false,
                deadline.saturating_duration_since(Instant::now()),
            )?;
            if replacement.capabilities != self.capabilities {
                return Err(AhapError::Protocol);
            }
            *s = replacement
                .state
                .into_inner()
                .map_err(|_| AhapError::Unavailable)?
                .ok_or(AhapError::Unavailable)?;
            if let Ok(mut side) = self.side.lock() {
                *side = s.side.clone();
            }
        }
        if s.init_pending {
            let result = rpc(
                s,
                "init",
                json!({}),
                deadline.saturating_duration_since(Instant::now()),
                &self.harness,
            );
            if let Err(cause) = result {
                s.poison();
                return Err(AhapError::Initialization {
                    phase: "init",
                    cause: Box::new(cause),
                });
            }
            s.init_pending = false;
            if method == "init" {
                return result;
            }
        }
        rpc(
            s,
            method,
            params,
            budget.rpc_timeout(deadline.saturating_duration_since(Instant::now())),
            &self.harness,
        )
    }
}

#[cfg(test)]
#[path = "ahap_tests.rs"]
mod tests;

/// Leave exactly this descriptor open in the child; every other descriptor keeps CLOEXEC.
fn keep_across_exec(cmd: &mut Command, held: std::fs::File) {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    // SAFETY: runs after fork and before exec, and only calls fcntl on a descriptor the
    // closure owns; it allocates nothing and touches no shared state.
    unsafe {
        cmd.pre_exec(move || {
            let fd = held.as_raw_fd();
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}
