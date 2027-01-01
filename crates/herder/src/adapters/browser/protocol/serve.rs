//! Browser RPC server loop.
//!
//! One AHAP connection per owner. A write (create, send) can stay in flight for minutes (the receipt
//! wait), and the owner used to answer nothing meanwhile: listings, status reads and the watchdog
//! timed out behind it. Now, once a call has been in flight longer than `GRACE`, reads that wait
//! behind it (and those that arrive later) are answered from what needs no tab
//! (`answer_while_busy`); everything else waits its turn. Requests are handled one after the other, in order,
//! but a write goes before the reads that wait ahead of it (`next_index`).

use super::super::{Config, sessions::read_gap};
use super::request::*;
use super::runner::*;
use super::*;
use serde_json::{Value, json};
use std::{collections::VecDeque, io, time::Duration};
use tokio::time::{Instant, sleep_until};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite};

/// How long a call may run before the reads behind it stop waiting for it.
pub(super) const GRACE: Duration = Duration::from_secs(8);
/// The pause between two ticks of a restless dispatcher.
const TICK: Duration = Duration::from_secs(1);

/// What the loop needs from a runner.
pub(super) trait Dispatcher {
    /// A copy of what a read needs while the dispatcher itself is borrowed by a call in flight.
    type Busy;
    fn busy(&self) -> Self::Busy;
    /// The answer to a read that arrives while another call is in flight; `None` for anything else.
    async fn answer_while_busy(busy: &Self::Busy, method: &str, params: &Value) -> Option<Result<Value, RpcError>>;
    async fn dispatch(&mut self, method: &str, params: &Value) -> Result<Value, RpcError>;
    async fn tab_ask(&self, id: &Value) -> Value;
    /// Whether there is work of the dispatcher's own (`tick`) to do while no request is there.
    fn restless(&self) -> bool { false }
    async fn tick(&mut self) {}
    /// End of the connection: reconcile and release what the dispatcher owns.
    async fn finish(&mut self) -> io::Result<()>;
}

// A status poll has no work for the page, even when a caller omitted the background flag.
fn tab_asker(method: &str, params: &Value) -> read_gap::Asker {
    match method {
        "watchdogObserve" | "listSessions" | "getSession" => read_gap::Asker::Background,
        _ => read_gap::Asker::of(params),
    }
}

#[cfg(test)]
#[path = "serve_busy_tab_tests.rs"]
mod busy_tab_tests;

#[test]
fn status_polls_do_not_extend_the_tab_lifetime() {
    use read_gap::Asker::*;
    for (method, background, expected) in [
        ("watchdogObserve", false, Background),
        ("getSession", false, Background),
        ("listSessions", false, Background),
        ("getSessionMessages", true, Background),
        ("getSessionMessages", false, Requested),
        ("sendMessage", false, Requested),
    ] {
        assert_eq!(tab_asker(method, &json!({"background": background})), expected, "{method}");
    }
}

impl Runner {
    fn maintains_tabs(&self) -> bool {
        !cfg!(test) && self.ready && self.config.provider == super::super::Provider::ChatGpt
            && self.config.browser_id.is_some() && self.config.bezbrowser.is_some()
    }
}

impl Dispatcher for Runner {
    type Busy = Config;
    fn busy(&self) -> Config {
        self.config.clone()
    }
    async fn answer_while_busy(config: &Config, method: &str, params: &Value) -> Option<Result<Value, RpcError>> {
        if method == "accountSync" { return Some(account_sync(config, params)); }
        if let Some(answer) = super::methods::local_draft_history(config, method, params) { return Some(Ok(answer)); }
        if config.provider == super::super::Provider::ChatGpt && matches!(method, "archiveSession" | "unarchiveSession") {
            return Some(super::session_id(params).and_then(|id| super::super::sessions::site_archive::want(config, id, method == "archiveSession")));
        }
        // A chat that a tab of this profile already shows is read from that tab at once (no claim of the anchor, no write
        // lock): only a chat nobody shows waits for the call in flight, and is refused after the grace.
        if method == "getSessionMessages" {
            // A passive claim must use the same idle accounting as a normal
            // read, even when it arrived while the dispatcher was occupied.
            let read = Box::pin(super::busy_read::passive(config, params));
            if let Some(rows) = read_gap::asked_by(tab_asker(method, params), read).await {
                return Some(Ok(rows));
            }
        }
        busy_read(config, method, params)
    }
    async fn dispatch(&mut self, method: &str, params: &Value) -> Result<Value, RpcError> {
        if self.closing.active() && method != "shutdown" {
            return Err(RpcError::Unavailable);
        }
        if self.initialized && self.ready && let Some(answer) = super::methods::local_draft_history(&self.config, method, params) {
            return Ok(answer);
        }
        let started = Instant::now();
        // A chat refused a moment ago is refused again at once (see `read_refusals`): the poll that repeats it every ~2 s costs nothing.
        if method == "getSessionMessages" && super::read_refusals::recently_refused(params) {
            crate::adapters::chatgpt::diag_emit(&super::outcome_line::tagged(
                "chatgpt read refused reason=recent_plain_read_unavailable".into(), params,
            ));
            return Err(RpcError::Unavailable);
        }
        let asker = tab_asker(method, params);
        let mark = |step| super::outcome_line::write_step(method, step).inspect(|line| crate::adapters::chatgpt::diag_emit(line));
        mark("begins");
        // On the heap: the future of a call is large, and a stack that holds copies of it overflows.
        let result = read_gap::asked_by(asker, Box::pin(Runner::dispatch(self, method, params))).await;
        mark("ends");
        if method == "getSessionMessages" { super::read_refusals::note(params, matches!(result, Err(RpcError::Unavailable))); }
        if matches!(method, "getSessionMessages" | "watchdogObserve" | "listSessions") {
            super::super::sessions::site_archive::sweep_if_due(&self.config, self.sessions.as_mut()).await;
        }
        if let Some(line) = super::outcome_line::of(method, &result) {
            let line = match super::super::cause::current() { Some(cause) => format!("{line} cause={cause}"), None => line };
            let line = format!("{line} ms={}", started.elapsed().as_millis()); // how long the call held the runner
            crate::adapters::chatgpt::diag_emit(&super::outcome_line::tagged(line, params));
        }
        result
    }
    async fn tab_ask(&self, id: &Value) -> Value {
        Runner::tab_ask(self, id).await
    }
    fn restless(&self) -> bool {
        !self.closing.active() && (self.maintains_tabs() || self.sessions.as_ref().map_or(self.reopen.is_some(), |sessions| sessions.tools_run() || sessions.text_runs_wait()))
    }
    async fn tick(&mut self) {
        if self.closing.active() { return; }
        if self.sessions.is_none() { Box::pin(self.reopen_kept()).await; }
        if let Some(sessions) = &mut self.sessions {
            sessions.press_tools().await;
            let result = Box::pin(sessions.step_text_runs(&self.config)).await;
            if let Err(error) = result {
                let _ = Box::pin(self.recover_anchor(error)).await;
            }
        }
        if self.maintains_tabs() {
            // Keep the sweep's page-probe state out of the server loop's future.
            Box::pin(super::super::tab_room::sweep_idle_if_due(&self.config)).await;
        }
    }
    async fn finish(&mut self) -> io::Result<()> {
        // Transport errors also reconcile the owned task before this scope ends.
        self.closing.finish(&mut self.sessions).await.map_err(|_| {
            io::Error::other("browser cleanup unconfirmed; remaining targets were not released")
        })
    }
}

/// Reads that must not wait behind a write: a listing shows what herder itself knows (its drafts),
/// everything that needs a tab answers "unavailable" now instead of timing out later.
pub(super) fn busy_read(config: &Config, method: &str, params: &Value) -> Option<Result<Value, RpcError>> {
    match method {
        "listSessions" if params["options"]["inventory"] == true => Some(Ok(Sessions::known_inventory(config))),
        "listSessions" => Some(
            limit(params.get("options").and_then(|o| o.get("limit")), 100, super::methods::LISTED)
                .and_then(|limit| Sessions::listing(config, limit, Vec::new())),
        ),
        "getSession" if params.pointer("/options/attachmentDeliveryOnly") == Some(&Value::Bool(true)) =>
            Some(super::session_id(params).and_then(|id| super::super::sessions::attachment_metadata(config, id))),
        // A draft is described by the store, so a create that is still confirming does not hide the others.
        "getSession" => Some(super::session_id(params).and_then(|id| Sessions::listed_row(config, id).map_or_else(|| Sessions::local_row(config, id), Ok))),
        "watchdogObserve" => Some(super::watchdog::while_busy(params)),
        "getSessionMessages" | "getArchiveObservation" | "getRawTranscript" => Some(Err(RpcError::Busy)),
        _ => None,
    }
}

/// The answer to a read that arrived while `call` was in flight since `since`: a busy refusal names that call, and the log of
/// the runner (one line a second at most, with how many were refused since) says which chat was refused.
async fn respond_while(output: &mut (impl AsyncWrite + Unpin), id: &Value, answer: Result<Value, RpcError>, call: &Call, refused: &Call, since: Instant) -> io::Result<()> {
    match answer {
        Err(RpcError::Busy) => {
            let age = since.elapsed().as_millis() as u64;
            note_busy(&call.method, &call.params, &refused.method, &refused.params, age);
            write_response(output, id, super::error::busy_frame(id, &call.method, age)).await
        }
        other => respond(output, id, other).await,
    }
}

fn note_busy(held: &str, held_params: &Value, refused: &str, params: &Value, age_ms: u64) {
    use std::sync::{Mutex, OnceLock};
    static LOG: OnceLock<Mutex<(std::time::Instant, u32)>> = OnceLock::new();
    let log = LOG.get_or_init(|| Mutex::new((std::time::Instant::now() - Duration::from_secs(60), 0)));
    let Ok(mut state) = log.lock() else { return };
    state.1 += 1;
    if state.0.elapsed() < Duration::from_secs(1) { return; }
    let count = std::mem::take(&mut state.1);
    state.0 = std::time::Instant::now();
    let held: String = held.chars().filter(|c| c.is_ascii_alphanumeric()).take(40).collect();
    let refused: String = refused.chars().filter(|c| c.is_ascii_alphanumeric()).take(40).collect();
    let line = format!("chatgpt busy refused {count} read(s): last method={refused} held_by={held}{} held_ms={age_ms}", super::outcome_line::held_chat(held_params));
    crate::adapters::chatgpt::diag_emit(&super::outcome_line::tagged(line, params));
}

async fn respond(output: &mut (impl AsyncWrite + Unpin), id: &Value, answer: Result<Value, RpcError>) -> io::Result<()> {
    let response = match answer {
        Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
        Err(error) => error.frame(id),
    };
    write_response(output, id, response).await
}

struct Call {
    id: Value,
    method: String,
    params: Value,
    /// When the runner read the request: a write that waited behind another call says so (`queued_ms`).
    arrived: Instant,
}

/// The reads that may wait: a user's send, a create or any other write goes before them in the queue.
fn background_read(method: &str) -> bool {
    matches!(method, "getSessionMessages" | "getArchiveObservation" | "getRawTranscript" | "watchdogObserve" | "listSessions" | "getSession")
}

/// Nothing moves over these: a shutdown answers the calls before it, a start comes before the calls behind it.
fn fixed(method: &str) -> bool {
    matches!(method, "initialize" | "init" | "shutdown")
}

/// Pure: the call to run next: the oldest write when only reads wait before it (a send is not stuck behind ten reads of the
/// scan), else the oldest call.
fn next_index(queue: &VecDeque<Call>) -> usize {
    queue.iter().position(|call| !background_read(&call.method)).filter(|&at| !fixed(&queue[at].method)).unwrap_or(0)
}

/// Pure: avoid queuing identical browser work, but don't refuse a second
/// archive observation: it reads the captured stream without claiming a tab.
fn duplicate_read(queue: &VecDeque<Call>, call: &Call) -> bool {
    call.method != "getArchiveObservation" && background_read(&call.method)
        && queue.iter().any(|queued| queued.method == call.method && queued.params == call.params)
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    fn call(method: &str, params: Value) -> Call {
        Call { id: Value::Null, method: method.into(), params, arrived: Instant::now() }
    }

    #[test]
    fn table_the_next_call_is_the_oldest_write_unless_a_start_or_an_end_stands_before_it() {
        let (read, send) = ("getSessionMessages", "sendMessage");
        for (methods, next) in [
            (vec![], 0), (vec![read, read], 0), (vec![read, read, send], 2), (vec![read, "cancelTurn", send], 1),
            (vec![read, "shutdown"], 0), (vec![read, "shutdown", send], 0), (vec!["init", read, send], 0),
        ] {
            let queue: VecDeque<Call> = methods.iter().map(|method| call(method, Value::Null)).collect();
            assert_eq!(next_index(&queue), next, "{methods:?}");
        }
    }

    #[test]
    fn table_only_the_same_read_with_the_same_parameters_is_a_duplicate() {
        let queue = VecDeque::from([call("getSessionMessages", json!({"id": "a", "limit": 50})), call("sendMessage", json!({"id": "a"}))]);
        for (method, params, duplicate) in [
            ("getSessionMessages", json!({"id": "a", "limit": 50}), true),
            ("getSessionMessages", json!({"id": "b", "limit": 50}), false),
            ("getSessionMessages", json!({"id": "a", "limit": 50, "recoverInputId": "x"}), false), // the receipt of a send
            ("watchdogObserve", json!({"id": "a", "limit": 50}), false),
            ("sendMessage", json!({"id": "a"}), false),
        ] {
            assert_eq!(duplicate_read(&queue, &call(method, params.clone())), duplicate, "{method} {params}");
        }
    }
}

/// Pure: the diag line of a call that stood in the queue for a second or more before it ran; `None` when it did not.
fn queued_line(method: &str, queued_ms: u64, params: &Value) -> Option<String> {
    (queued_ms >= 1_000).then(|| super::outcome_line::tagged(format!("chatgpt queued method={} queued_ms={queued_ms}", method.chars().filter(|c| c.is_ascii_alphanumeric()).take(40).collect::<String>()), params))
}

#[test]
fn a_call_that_waited_a_second_says_how_long() {
    assert_eq!(queued_line("sendMessage", 20_500, &json!({"id": "chatgpt::6b2dceaf-52c8"})).as_deref(), Some("chatgpt queued method=sendMessage queued_ms=20500 chat=6b2dceaf"));
    assert_eq!(queued_line("sendMessage", 999, &json!({})), None);
}

#[tokio::test(start_paused = true)]
async fn a_restless_dispatcher_ticks_until_it_is_done_and_a_request_is_still_answered() {
    use tokio::io::AsyncWriteExt;
    struct Fake { left: u32, seen: Vec<String> }
    impl Dispatcher for Fake {
        type Busy = ();
        fn busy(&self) {}
        async fn answer_while_busy(_: &(), _: &str, _: &Value) -> Option<Result<Value, RpcError>> { None }
        async fn dispatch(&mut self, method: &str, _: &Value) -> Result<Value, RpcError> {
            self.seen.push(method.to_owned());
            Ok(Value::Null)
        }
        async fn tab_ask(&self, _: &Value) -> Value { Value::Null }
        fn restless(&self) -> bool { self.left > 0 }
        async fn tick(&mut self) { self.left -= 1; self.seen.push("tick".into()); }
        async fn finish(&mut self) -> io::Result<()> { Ok(()) }
    }
    let (mut client, server) = tokio::io::duplex(1024);
    let mut fake = Fake { left: 3, seen: Vec::new() };
    let asking = async move {
        let request = format!("{}\n", json!({"jsonrpc":"2.0","id":1,"method":"getSession","params":{}}));
        let (start, end) = request.split_at(20);
        client.write_all(start.as_bytes()).await.unwrap(); // half a line: nothing of it is lost
        tokio::time::sleep(TICK * 3 / 2).await;
        client.write_all(end.as_bytes()).await.unwrap();
        // Requests that leave no pause of a tick between them do not keep the dispatcher from its work.
        for _ in 0..5 {
            tokio::time::sleep(TICK * 2 / 5).await;
            client.write_all(request.as_bytes()).await.unwrap();
        }
    };
    let (served, ()) = tokio::join!(serve_with(&mut fake, tokio::io::BufReader::new(server), tokio::io::sink(), GRACE), asking);
    served.unwrap();
    assert_eq!(fake.seen.iter().filter(|what| *what == "tick").count(), 3, "{:?}", fake.seen);
    assert_eq!(fake.seen.len(), 9, "every request is answered: {:?}", fake.seen);
    assert_ne!(fake.seen.last().map(String::as_str), Some("tick"), "{:?}", fake.seen);
}

enum Frame {
    Eof,
    /// An error frame to write, the line was not a request.
    Reply(Value),
    Call(Call),
}

/// The next request line. Cancel-safe for `select!`: bytes read so far stay in `line` and are
/// cleared only when a frame is complete.
async fn next_frame(input: &mut (impl AsyncBufRead + Unpin), line: &mut Vec<u8>) -> io::Result<Frame> {
    let size = (&mut *input).take(MAX_FRAME as u64 + 1).read_until(b'\n', line).await?;
    if size == 0 && line.is_empty() {
        return Ok(Frame::Eof);
    }
    if line.len() > MAX_FRAME || !line.ends_with(b"\n") {
        if !line.ends_with(b"\n") {
            loop {
                let buffered = input.fill_buf().await?;
                if buffered.is_empty() {
                    break;
                }
                if let Some(end) = buffered.iter().position(|byte| *byte == b'\n') {
                    input.consume(end + 1);
                    break;
                }
                let size = buffered.len();
                input.consume(size);
            }
        }
        line.clear();
        return Ok(Frame::Reply(RpcError::TooLarge.frame(&Value::Null)));
    }
    let bytes = std::mem::take(line);
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Box::pin(next_frame(input, line)).await;
    }
    let parsed: Value = match serde_json::from_slice(&bytes) {
        Ok(parsed) => parsed,
        Err(_) => return Ok(Frame::Reply(RpcError::Parse.frame(&Value::Null))),
    };
    Ok(match request(&parsed) {
        Ok((id, method, params)) => Frame::Call(Call { id: id.clone(), method: method.to_owned(), params: params.clone(), arrived: Instant::now() }),
        Err(error) => Frame::Reply(error.frame(&Value::Null)),
    })
}

/// Does the dispatcher's own work when its time has come, also between requests that follow each other without a pause.
async fn tick_if_due<D: Dispatcher>(dispatcher: &mut D, due: &mut Instant) {
    if tick_due(dispatcher.restless(), Instant::now(), *due) {
        dispatcher.tick().await;
        *due = Instant::now() + TICK;
    }
}

/// Pure: whether the dispatcher's own work has its turn now.
fn tick_due(restless: bool, now: Instant, due: Instant) -> bool {
    restless && now >= due
}

#[test]
fn table_only_a_restless_dispatcher_ticks_and_not_before_its_time() {
    let due = Instant::now() + TICK;
    for (restless, now, expected) in [(true, due, true), (true, due + TICK, true), (true, due - TICK / 2, false), (false, due + TICK, false)] {
        assert_eq!(tick_due(restless, now, due), expected, "{restless}");
    }
}

/// The next request; while none comes the dispatcher does its own work.
async fn next_frame_or_ticks<D: Dispatcher>(dispatcher: &mut D, due: &mut Instant, input: &mut (impl AsyncBufRead + Unpin), line: &mut Vec<u8>) -> io::Result<Frame> {
    // A request that has begun is read to its end: half of one is not left behind for a tick.
    while dispatcher.restless() && line.is_empty() {
        if let Ok(frame) = tokio::time::timeout_at(*due, next_frame(input, line)).await {
            return frame;
        }
        tick_if_due(dispatcher, due).await;
    }
    next_frame(input, line).await
}

/// Run one call. Frames that arrive meanwhile are answered (reads) or queued (everything else).
/// Returns whether the call was a successful `shutdown`.
async fn run_call<D: Dispatcher>(
    dispatcher: &mut D,
    call: Call,
    input: &mut (impl AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
    output: &mut (impl AsyncWrite + Unpin),
    queue: &mut VecDeque<Call>,
    eof: &mut bool,
    grace: Duration,
) -> io::Result<bool> {
    let busy = dispatcher.busy();
    let started = Instant::now();
    if let Some(line) = queued_line(&call.method, call.arrived.elapsed().as_millis() as u64, &call.params) { crate::adapters::chatgpt::diag_emit(&line); }
    async fn answer_busy<D: Dispatcher>(busy: &D::Busy, call: &Call) -> Option<Result<Value, RpcError>> {
        D::answer_while_busy(busy, &call.method, &call.params).await
    }
    let result = {
        // The call is boxed first: its state is large, and moving it by value into another future overflows a debug stack.
        let work = Box::pin(dispatcher.dispatch(&call.method, &call.params));
        let mut flight = Box::pin(super::super::cause::scoped(work));
        let due = sleep_until(Instant::now() + grace);
        tokio::pin!(due);
        let mut late = false;
        // A shutdown owns its cleanup deadline. Do not suspend its future in
        // order to start a passive browser read or claim a tab being released.
        let allow_busy_reads = call.method != "shutdown";
        loop {
            if *eof && late {
                break (&mut flight).await;
            }
            tokio::select! {
                biased;
                result = &mut flight => break result,
                () = &mut due, if !late => {
                    late = true;
                    if !allow_busy_reads { continue; }
                    // The reads that were already waiting behind this call.
                    let mut waiting = VecDeque::new();
                    for other in std::mem::take(queue) {
                        match answer_busy::<D>(&busy, &other).await {
                            Some(answer) => respond_while(output, &other.id, answer, &call, &other, started).await?,
                            None => waiting.push_back(other),
                        }
                    }
                    *queue = waiting;
                }
                frame = next_frame(input, line), if !*eof => match frame? {
                    Frame::Eof => *eof = true,
                    Frame::Reply(reply) => write_response(output, &Value::Null, reply).await?,
                    Frame::Call(other) => match if (late || other.method == "accountSync") && allow_busy_reads { answer_busy::<D>(&busy, &other).await } else { None } {
                        Some(answer) => respond_while(output, &other.id, answer, &call, &other, started).await?,
                        None if duplicate_read(queue, &other) => respond_while(output, &other.id, Err(RpcError::Busy), &call, &other, started).await?,
                        None => queue.push_back(other),
                    },
                },
            }
        }
    };
    let (result, cause) = result;
    let shutdown = call.method == "shutdown" && result.is_ok();
    let id = &call.id;
    let response = match result {
        Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
        // Legacy callers keep the exact refusal; hint-aware callers decide at the cap.
        Err(RpcError::TabLimit(_) | RpcError::TabAsk)
            if !crate::adapters::ahap::tab_limit::hints(&call.method, &call.params) =>
        {
            RpcError::TabLimit([0; 8]).frame(id)
        }
        Err(RpcError::TabAsk) => dispatcher.tab_ask(id).await,
        Err(error) => error.frame_with_cause(id, cause),
    };
    write_response(output, id, response).await?;
    Ok(shutdown)
}

pub(super) async fn serve_with<D: Dispatcher>(
    dispatcher: &mut D,
    mut input: impl AsyncBufRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
    grace: Duration,
) -> io::Result<()> {
    let mut line = Vec::new();
    let mut queue: VecDeque<Call> = VecDeque::new();
    let mut eof = false;
    let mut due = Instant::now() + TICK;
    let transport = async {
        loop {
            tick_if_due(dispatcher, &mut due).await;
            let call = match queue.remove(next_index(&queue)) {
                Some(call) => call,
                None if eof => break,
                None => match next_frame_or_ticks(dispatcher, &mut due, &mut input, &mut line).await? {
                    Frame::Eof => break,
                    Frame::Reply(reply) => {
                        write_response(&mut output, &Value::Null, reply).await?;
                        continue;
                    }
                    Frame::Call(call) => call,
                },
            };
            if run_call(dispatcher, call, &mut input, &mut line, &mut output, &mut queue, &mut eof, grace).await? {
                break;
            }
        }
        Ok::<(), io::Error>(())
    }
    .await;
    let finished = dispatcher.finish().await;
    transport.and(finished)
}

pub(in crate::adapters::browser) async fn serve(
    config: Config,
    input: impl AsyncBufRead + Unpin,
    output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let mut runner = Runner { config, initialized: false, ready: false, sessions: None, reopen: None, closing: Default::default() };
    serve_with(&mut runner, input, output, GRACE).await
}

#[tokio::test(start_paused = true)]
async fn identical_queued_archive_reads_reply_to_both_requests() {
    struct Fake;
    impl Dispatcher for Fake {
        type Busy = ();
        fn busy(&self) -> Self::Busy {}
        async fn answer_while_busy(_: &(), _: &str, _: &Value) -> Option<Result<Value, RpcError>> {
            None
        }
        async fn dispatch(&mut self, method: &str, _: &Value) -> Result<Value, RpcError> {
            if method == "sendMessage" {
                // The in-memory input is exhausted before virtual time is advanced.
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            Ok(json!(method))
        }
        async fn tab_ask(&self, _: &Value) -> Value { Value::Null }
        async fn finish(&mut self) -> io::Result<()> { Ok(()) }
    }

    let input = ["sendMessage", "getArchiveObservation", "getArchiveObservation"]
        .into_iter()
        .enumerate()
        .map(|(id, method)| format!("{}\n", json!({"jsonrpc":"2.0","id":id,"method":method,"params":{"id":"chat"}})))
        .collect::<String>();
    let mut replies = Vec::new();
    serve_with(&mut Fake, tokio::io::BufReader::new(input.as_bytes()), &mut replies, GRACE).await.unwrap();
    let replies: Vec<Value> = String::from_utf8(replies).unwrap().lines()
        .map(|line| serde_json::from_str(line).unwrap()).collect();
    for id in [1, 2] {
        let reply = replies.iter().find(|row| row["id"] == json!(id)).unwrap();
        assert_eq!(reply["result"], "getArchiveObservation", "{reply}");
    }
}

#[tokio::test(start_paused = true)]
async fn shutdown_deadline_is_not_held_by_queued_passive_browser_reads() {
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    use tokio::io::AsyncWriteExt;
    struct Fake(Arc<AtomicUsize>);
    impl Dispatcher for Fake {
        type Busy = Arc<AtomicUsize>;
        fn busy(&self) -> Self::Busy { self.0.clone() }
        async fn answer_while_busy(busy: &Self::Busy, _: &str, _: &Value) -> Option<Result<Value, RpcError>> {
            busy.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_secs(30)).await;
            Some(Err(RpcError::Unavailable))
        }
        async fn dispatch(&mut self, method: &str, _: &Value) -> Result<Value, RpcError> {
            assert_eq!(method, "shutdown");
            tokio::time::sleep(Duration::from_secs(10)).await;
            Ok(Value::Null)
        }
        async fn tab_ask(&self, _: &Value) -> Value { Value::Null }
        async fn finish(&mut self) -> io::Result<()> { Ok(()) }
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let mut fake = Fake(calls.clone());
    let (mut client, server) = tokio::io::duplex(1024);
    let started = Instant::now();
    let send = async {
        for (id, method) in [(1, "shutdown"), (2, "getSessionMessages")] {
            let request = format!("{}\n", json!({"jsonrpc":"2.0","id":id,"method":method,"params":{}}));
            client.write_all(request.as_bytes()).await.unwrap();
        }
        client.shutdown().await.unwrap();
    };
    let (served, ()) = tokio::join!(serve_with(&mut fake, tokio::io::BufReader::new(server), tokio::io::sink(), GRACE), send);
    served.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(started.elapsed(), Duration::from_secs(10));
}
