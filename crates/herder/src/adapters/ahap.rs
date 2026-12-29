//! Instance-bound AHAP v0.1 JSON-RPC over stdio.
//! Mutations are never replayed after any possible write. One replacement
//! is allowed only when local transport proves zero request bytes were sent.
mod call;
mod account;
mod call_budget;
mod env;
mod farewell;
mod live;
mod read_failure;
mod question_events;
mod replace;
mod replace_decide;
#[cfg(all(test, unix))]
#[path = "ahap/replace_tests.rs"]
mod replace_tests;
mod recovery;
mod shutdown;
mod side;
mod writer;
pub use farewell::{dismiss_all, patience};
pub use read_failure::ReadFailure;
pub use replace::{ReplaceError, RunnerLaunch};
use live::Live;
use read_failure::safe_read;
use side::Side;
#[path = "ahap_decide.rs"]
mod decide;
pub(crate) mod tab_limit;
use crate::domain::adapter::BrowserSendDiagnostic;
use decide::{admitted_turn_failed, browser_send_unconfirmed, codex_create_quota_not_submitted, not_submitted_reason};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::{BufRead, BufReader, Read},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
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
    TurnFailed { reason: String, data: Value },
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
    writer: writer::Writer,
    rx: Receiver<Result<Value, FrameError>>,
    side: std::sync::Arc<Side>,
    next_id: u64,
    usable: bool,
    transport_closed: bool,
    write_restart_safe: bool,
    eof: Arc<AtomicBool>,
    timeout_reaped: bool,
    init_pending: bool,
    owned_questions_ready:bool,
    instance: String,
    #[cfg(test)]
    timeout_exited_before_poison: Option<bool>,
}
pub struct AhapClient {
    instance_id: String,
    harness: String,
    timeout: Duration,
    // Replaced as one unit by a runner swap; readers take a snapshot.
    live: RwLock<Arc<Live>>,
    // The mutex protects a short checkout, never the subprocess RPC itself.
    // Waiters sleep within their own bounded queue deadline.
    state: Mutex<Option<State>>,
    available: Condvar,
    // One swap at a time; a second caller is Busy.
    replace_gate: Mutex<()>,
    // Set while a swap holds the checkout: overtaking reads wait for it instead.
    swapping: AtomicBool,
    // The owner holds this runner's writer lease: only the owner may start another one.
    owner_managed: bool,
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
        if !farewell::kills(farewell::leaving()) {
            return;
        }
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
            self.side.end();
        }
        #[cfg(not(unix))]
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.side.end();
        }
    }
}
impl Drop for State {
    fn drop(&mut self) {
        self.poison();
    }
}
fn frames(
    out: impl Read,
    mut notices: account::Observer,
    tx: mpsc::SyncSender<Result<Value, FrameError>>,
    side: std::sync::Arc<Side>,
    eof: Arc<AtomicBool>,
    owned_question_events: Arc<AtomicBool>,
) {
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
            eof.store(true, Ordering::Release);
            return;
        }
        if n as u64 > MAX_FRAME || line.last() != Some(&b'\n') {
            let _ = tx.send(Err(FrameError::Protocol));
            return;
        }
        let parsed = serde_json::from_slice::<Value>(&line).map_err(|_| FrameError::Protocol);
        if let Ok(frame) = &parsed { notices.observe(&frame["result"]); }
        if parsed.as_ref().is_ok_and(|frame|
            question_events::consume(frame,&owned_question_events) || side.routes(frame)) {
            continue;
        }
        if tx.send(parsed).is_err() {
            return;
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
    let started = Instant::now();
    let deadline = started + timeout;
    if !s.usable || farewell::leaving() {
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
    if s.writer.send(writer::Order::Write(data, ack)).is_err() {
        s.close_before_send();
        return Err(AhapError::BeforeSend);
    }
    match ack_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Ok(())) => (),
        Ok(Err(writer::Failure::NotWritten)) => {
            s.close_before_send();
            return Err(AhapError::BeforeSend);
        }
        Err(mpsc::RecvTimeoutError::Timeout) => return Err(s.rpc_timeout(method, started.elapsed())),
        _ => {
            s.close_after_send(method);
            return Err(AhapError::OutcomeUnknown);
        }
    }
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(s.rpc_timeout(method, started.elapsed()));
        }
        let frame = match s.rx.recv_timeout(remaining) {
            Ok(Ok(v)) => v,
            Ok(Err(FrameError::Protocol)) => return Err(protocol_failure(s, method)),
            Ok(Err(FrameError::Io)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                s.close_after_send(method);
                return Err(AhapError::OutcomeUnknown);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => return Err(s.rpc_timeout(method, started.elapsed())),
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
            } else if let Some(failure) = admitted_turn_failed(method, &object["error"]) {
                failure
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
            } else if method == "createSession"
                && object["error"]["data"]["outcome"] == "not_created" {
                AhapError::NotSubmitted("Adapter confirmed no creation".into())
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
        Self::open_inner(config, false, None, None,false)
    }
    /// Verify AHAP metadata immediately, but defer account initialization to
    /// the first supported operation. Intended for browser owner composition.
    pub fn open_lazy_init(config: AhapConfig) -> Result<Self, AhapError> {
        Self::open_inner(config, true, None, None,false)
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
        Self::open_inner(config, lazy_init, Some(startup_timeout), held,false)
    }

    /// The authenticated native owner composition alone supplies a verified
    /// principal and exact instance. Mere AHAP capability or ambient metadata
    /// never activates the owner question watch on a generic runner.
    pub fn open_owned_claude_question_runner(
        config:AhapConfig,startup_timeout:Duration,held:Option<std::fs::File>,
        principal:&crate::auth::identity::VerifiedPrincipal,instance:&crate::domain::address::InstanceRef,
    )->Result<Self,AhapError>{
        use crate::adapters::claude::owner_binding::{OwnerLaunchBinding,OWNER_BINDING_ENV};
        let metadata=config.env.iter().filter(|(key,_)|key==OWNER_BINDING_ENV).collect::<Vec<_>>();
        let binding=OwnerLaunchBinding::from_launch(
            metadata.first().map(|(_,value)|value.as_str()),&config.args
        ).map_err(|_|AhapError::InvalidConfig)?;
        if startup_timeout.is_zero()||config.harness!="claude"||config.instance_id!=instance.instance_id
            ||metadata.len()!=1||!binding.is_some_and(|binding|binding.matches_verified(principal,instance))
            ||!matches!(config.executable.file_name().and_then(|name|name.to_str()),
                Some("herder_claude_ahap"|"herder_native_stdio")){
            return Err(AhapError::InvalidConfig);
        }
        Self::open_inner(config,false,Some(startup_timeout),held,true)
    }
    fn open_inner(
        config: AhapConfig,
        lazy_init: bool,
        startup_timeout: Option<Duration>,
        held: Option<std::fs::File>,
        allow_owner_question_events:bool,
    ) -> Result<Self, AhapError> {
        if config.instance_id.is_empty()
            || config.harness.is_empty()
            || !config.executable.is_absolute()
            || !config.cwd.is_absolute()
            || config.timeout.is_zero()
        {
            return Err(AhapError::InvalidConfig);
        }
        if farewell::leaving() {
            return Err(AhapError::Unavailable);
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
        let owner_managed = held.is_some();
        #[cfg(unix)]
        if let Some(held) = held {
            keep_across_exec(&mut cmd, held);
        }
        // The owner lease must be inherited by exactly this child. Windows
        // has no Unix pre_exec/CLOEXEC contract; never spawn an owner-managed
        // writer without an equivalent restricted handle inheritance proof.
        #[cfg(not(unix))]
        if owner_managed {
            return Err(AhapError::Initialization {
                phase: "owner_lease_inheritance",
                cause: Box::new(AhapError::Unsupported),
            });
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
        let eof = Arc::new(AtomicBool::new(false));
        let pump_eof = eof.clone();
        let event_gate=Arc::new(AtomicBool::new(false));
        let pump_events=event_gate.clone();
        farewell::remember(&config.instance_id, &side, &eof);
        let notices = account::Observer::new(&config);
        thread::spawn(move || {
            frames(out, notices, tx, pump_side.clone(), pump_eof,pump_events.clone());
            pump_side.output_ended();
            if pump_events.swap(false,Ordering::AcqRel){
                // The exact subscribed runner ended; its outstanding question
                // projection must be refreshed, not left as a live form.
                crate::mcp::catalog_watch::question_changed();
            }
        });
        thread::spawn(move || writer::writes(input, write_rx));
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
            write_restart_safe: false,
            eof,
            timeout_reaped: false,
            init_pending: false,
            owned_questions_ready:false,
            instance: config.instance_id.clone(),
            #[cfg(test)]
            timeout_exited_before_poison: None,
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
        if init["capabilities"]["accountSync"] == true {
            account::start(&side, &config.harness, &state.eof, deadline)?;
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
        if allow_owner_question_events && !lazy_init && methods.contains("subscribeEvents")
            && init["capabilities"][question_events::CAPABILITY]==true {
            // Arm before the subscribe request so a valid event immediately
            // following its acknowledgment cannot race the reader.
            event_gate.store(true,Ordering::Release);
            if let Err(cause)=rpc(&mut state,"subscribeEvents",json!({}),
                deadline.saturating_duration_since(Instant::now()),&config.harness) {
                event_gate.store(false,Ordering::Release);
                if !state.usable {
                    return Err(AhapError::Initialization{phase:"question-subscribe",cause:Box::new(cause)});
                }
                crate::qlog!("Owned Claude question event subscription unavailable");
            }
        }
        if allow_owner_question_events && event_gate.load(Ordering::Acquire)
            && init["capabilities"][crate::adapters::claude::private_questions::PRIVATE_CAPABILITY]==true {
            // Private list is the activation handshake. Only this verified
            // opener can bypass the generic public method dispatcher.
            let initial=rpc(&mut state,crate::adapters::claude::private_questions::LIST,json!({}),
                deadline.saturating_duration_since(Instant::now()),&config.harness)
                .map_err(|cause|AhapError::Initialization{phase:"owner-question-activation",cause:Box::new(cause)})?;
            if !initial["questions"].is_array(){
                return Err(AhapError::Initialization{phase:"owner-question-activation",cause:Box::new(AhapError::Protocol)});
            }
            state.owned_questions_ready=true;
        }
        let live = Live {
            allow_owner_question_events,
            concurrent_reads: init.pointer("/capabilities/concurrentReads")
                == Some(&Value::Bool(true)),
            capabilities: Arc::new(init["capabilities"].clone()),
            methods,
            side,
            listed: Arc::default(),
            config: config.clone(),
        };
        Ok(Self {
            instance_id: config.instance_id,
            harness: config.harness,
            timeout: config.timeout,
            live: RwLock::new(Arc::new(live)),
            state: Mutex::new(Some(state)),
            available: Condvar::new(),
            replace_gate: Mutex::new(()),
            swapping: AtomicBool::new(false),
            owner_managed,
        })
    }
    #[cfg(unix)]
    fn owned_question_rpc(&self,principal:&crate::auth::identity::VerifiedPrincipal,
        instance:&crate::domain::address::InstanceRef,method:&str,params:Value)->Result<Value,AhapError>{
        use crate::adapters::claude::owner_binding::{OwnerLaunchBinding,OWNER_BINDING_ENV};
        use crate::adapters::claude::private_questions as private;
        if !private::is_private(method){return Err(AhapError::Unsupported);}
        let mut lease=self.checkout(Instant::now()+Duration::from_secs(3))?;
        let live=self.live();
        let metadata=live.config.env.iter().filter(|(k,_)|k==OWNER_BINDING_ENV).collect::<Vec<_>>();
        let binding=OwnerLaunchBinding::from_launch(metadata.first().map(|(_,v)|v.as_str()),&live.config.args)
            .map_err(|_|AhapError::Unsupported)?;
        let state=lease.state.as_mut().expect("checked out AHAP state");
        if !live.allow_owner_question_events || !state.owned_questions_ready ||
            self.harness!="claude" || self.instance_id!=instance.instance_id || metadata.len()!=1 ||
            !binding.is_some_and(|binding|binding.matches_verified(principal,instance)) {
            return Err(AhapError::Unsupported);
        }
        // No recovery/retry on mutations. The private answer has one
        // native request identity and the independent receipt is read-only.
        rpc(state,method,params,Duration::from_secs(3),&self.harness)
    }

    #[cfg(unix)]
    pub fn owned_claude_questions(&self,principal:&crate::auth::identity::VerifiedPrincipal,
        instance:&crate::domain::address::InstanceRef)->Result<Value,AhapError>{
        self.owned_question_rpc(principal,instance,crate::adapters::claude::private_questions::LIST,json!({}))
    }

    #[cfg(unix)]
    pub fn owned_claude_question_answer(&self,principal:&crate::auth::identity::VerifiedPrincipal,
        address:&crate::domain::address::SessionAddress,id:&str,answers:std::collections::BTreeMap<String,Vec<String>>)
        ->Result<bool,AhapError>{
        use crate::adapters::claude::private_questions as private;
        if !private::valid_id(id)||!private::valid_session(&address.native_session_id)||!private::valid_answer(&answers){
            return Err(AhapError::InvalidConfig);
        }
        let result=self.owned_question_rpc(principal,&address.instance,private::ANSWER,
            json!({"nativeSessionId":address.native_session_id,"id":id,"answers":answers}));
        match result {
            Ok(value) if value["status"]=="submitted_unconfirmed"=>{},
            Err(AhapError::OutcomeUnknown)=>{},
            Err(error)=>return Err(error),
            Ok(_)=>return Err(AhapError::OutcomeUnknown),
        }
        // Acknowledge only exact native readback. A short wait reduces normal
        // latency/unknowns without replaying the answer on missing evidence.
        for _ in 0..10 {
            let receipt=self.owned_question_rpc(principal,&address.instance,private::RECEIPT,
                json!({"nativeSessionId":address.native_session_id,"id":id}));
            match receipt{
                Ok(value) if value["status"]=="resolved"=>return Ok(true),
                Ok(value) if value["status"]=="submitted_unconfirmed"=>std::thread::sleep(Duration::from_millis(50)),
                _=>return Ok(false),
            }
        }
        Ok(false)
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }
    /// Harness verified against the adapter's AHAP initialize response.
    pub fn harness(&self) -> &str {
        &self.harness
    }
    /// Adapter-advertised initialize capabilities, preserved without inference. The snapshot is
    /// the one of the runner in place now.
    pub fn capabilities(&self) -> Arc<Value> {
        self.live().capabilities.clone()
    }
    pub fn supports(&self, method: &str) -> bool {
        self.live().methods.contains(method)
    }
}

#[cfg(test)]
#[test]
fn closed_transport_only_restarts_for_safe_reads() {
    for (closed, reaped, method, expected) in [
        (true, false, "listSessions", true),
        (true, false, "getSessionMessages", true),
        (false, false, "listSessions", false),
        (false, true, "listSessions", true),
        (false, true, "getSessionMessages", true),
        (false, true, "getSession", true),
        (true, false, "getRawTranscript", true),
        (false, true, "a method nobody declared", false),
        (true, false, "sendMessage", false),
        (false, true, "sendMessage", false),
        (false, true, "createSession", false),
        (false, true, "init", false),
    ] {
        assert_eq!(decide::should_restart(closed, reaped, method), expected, "{method}");
    }
}
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[path = "ahap_tests.rs"]
mod tests;

/// Leave exactly this descriptor open in the child; every other descriptor keeps CLOEXEC.
#[cfg(unix)]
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


#[cfg(all(test, not(unix)))]
#[test]
fn owner_managed_runner_never_starts_without_proven_handle_inheritance() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let held = std::fs::File::create(path.join("lease")).unwrap();
    let config = AhapConfig {
        instance_id: "fixture".into(), harness: "fixture".into(),
        executable: path.join("nonexistent-runner"), args: vec![],
        cwd: path.into(), env: vec![], timeout: Duration::from_secs(2),
    };
    assert!(matches!(
        AhapClient::open_bounded_startup_holding(config, false, Duration::from_secs(2), Some(held)),
        Err(AhapError::Initialization {phase: "owner_lease_inheritance", cause})
            if matches!(*cause, AhapError::Unsupported)
    ));
}
