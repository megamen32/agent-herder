//! Shared fixture for the ZCode stdio tests. A fake official ZCode server speaks the native
//! frame protocol of `adapters/zcode/connection.rs`: the host capability POST, the
//! authenticated WebSocket, the host keepalive (`200`), RPC replies (`201`/`202`), listener
//! frames (`204`) and conversation snapshots. A `Scenario` picks the session state and the
//! failures. The driver runs the built `herder_zcode_ahap` binary over stdio with a temporary
//! home that holds the human-stop file, the lease journal and the native SQLite store.
#![allow(dead_code)]

use futures_util::{SinkExt, StreamExt};
use herder::application::adapter_lease::{Store, Step};
use herder::adapters::external_registry::Backend;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;

pub const HELD: &str = "held-session";
pub const FREE: &str = "free-session";
pub const NEW_SESSION: &str = "new-session";
pub const COLD_CONTINUATION: &str = "cold-queue-subscription-v1";
const SUB: &str = "sub-1";
const EPOCH: &str = "epoch-1";
const RUNTIME_NOT_READY: &str = "Session runtime is not ready";

/// What the fake native server does for this test.
#[derive(Clone, Copy, Default)]
pub struct Scenario {
    /// The session is not loaded: `readSession` answers runtime-not-ready until a subscribe
    /// (the lifecycle boundary) restores it.
    pub cold: bool,
    /// Close the socket on the first `sendConversationCommandV4` without answering it.
    pub drop_on_send: bool,
    /// The n-th (1-based) `readSession` after the draft was created answers with a remote error.
    pub fail_read_at: Option<usize>,
    /// The restored snapshot holds a queued item, so the cold proof fails after the boundary.
    pub queue_not_empty: bool,
    /// The cold session is restored as an unsent draft: phase `draft`, no history.
    pub cold_draft: bool,
    /// The n-th (1-based) `readSession` of any kind answers with a remote error.
    pub refuse_read_any_at: Option<usize>,
    /// The native turn event that `readSessionEvents` reports for the last sync prompt.
    pub turn_event: Option<&'static str>,
}

#[derive(Default)]
struct Counters {
    connections: AtomicUsize,
    reads: AtomicUsize,
    draft_reads: AtomicUsize,
    subscribes: AtomicUsize,
    sends: AtomicUsize,
    creates: AtomicUsize,
    prompts: AtomicUsize,
    sent: Mutex<Vec<Value>>,
}

struct Shared {
    scenario: Scenario,
    counters: Arc<Counters>,
    /// `(loaded, draft)` of the one session the fake knows about.
    state: Mutex<(bool, bool)>,
    /// The `inputId` of the last synchronous prompt, which the turn event names.
    last_input: Mutex<String>,
}

/// Handle of a running fake. Counters are read by the tests after the binary exits.
pub struct Fake {
    counters: Arc<Counters>,
}

impl Fake {
    /// Starts the fake for `server_root` (`<home>/.zcode/server`) and publishes its status.
    pub fn spawn(server_root: &Path, scenario: Scenario) -> Fake {
        let run = server_root.join("run");
        std::fs::create_dir_all(&run).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::fs::write(
            run.join("status.json"),
            json!({"state":"ready","host":"127.0.0.1","port":port}).to_string(),
        )
        .unwrap();
        let token = run.join("ingress-token");
        std::fs::write(&token, "fixture-token\n").unwrap();
        std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
        let counters = Arc::new(Counters::default());
        let shared = Arc::new(Shared {
            scenario,
            counters: counters.clone(),
            state: Mutex::new((!scenario.cold, scenario.cold_draft)),
            last_input: Mutex::new(String::new()),
        });
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        return;
                    };
                    shared.counters.connections.fetch_add(1, Ordering::SeqCst);
                    tokio::spawn(serve_one(stream, shared.clone()));
                }
            });
        });
        Fake { counters }
    }

    pub fn connections(&self) -> usize {
        self.counters.connections.load(Ordering::SeqCst)
    }
    pub fn reads(&self) -> usize {
        self.counters.reads.load(Ordering::SeqCst)
    }
    pub fn subscribes(&self) -> usize {
        self.counters.subscribes.load(Ordering::SeqCst)
    }
    pub fn sends(&self) -> usize {
        self.counters.sends.load(Ordering::SeqCst)
    }
    pub fn prompts(&self) -> usize {
        self.counters.prompts.load(Ordering::SeqCst)
    }

    pub fn creates(&self) -> usize {
        self.counters.creates.load(Ordering::SeqCst)
    }
    /// The envelopes the native server received, in order.
    pub fn sent(&self) -> Vec<Value> {
        self.counters.sent.lock().unwrap().clone()
    }
}

// ---- native frame codec (the same wire format as `connection.rs`) ----

fn varint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn encode(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Array(items) => {
            out.push(4);
            varint(items.len() as u64, out);
            for item in items {
                encode(item, out);
            }
        }
        Value::String(text) => {
            out.push(1);
            varint(text.len() as u64, out);
            out.extend(text.as_bytes());
        }
        Value::Number(n) if n.as_u64().is_some() => {
            out.push(6);
            varint(n.as_u64().unwrap_or_default(), out);
        }
        other => {
            let bytes = serde_json::to_vec(other).unwrap();
            out.push(5);
            varint(bytes.len() as u64, out);
            out.extend(bytes);
        }
    }
}

/// One framed message: `[kind, id]` header, then the payload.
fn frame(kind: u64, id: u64, payload: &Value) -> Message {
    let mut body = Vec::new();
    encode(&json!([kind, id]), &mut body);
    encode(payload, &mut body);
    let mut bytes = vec![0; 13];
    bytes[0] = 1;
    bytes[9..13].copy_from_slice(&(body.len() as u32).to_be_bytes());
    bytes.extend(body);
    Message::Binary(bytes.into())
}

fn take_varint(bytes: &[u8], cursor: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = *bytes.get(*cursor)?;
        *cursor += 1;
        value |= u64::from(byte & 0x7f).checked_shl(shift)?;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
    }
}

fn read_value(bytes: &[u8], cursor: &mut usize) -> Option<Value> {
    let kind = *bytes.get(*cursor)?;
    *cursor += 1;
    match kind {
        0 => Some(Value::Null),
        4 => {
            let count = take_varint(bytes, cursor)?;
            (0..count)
                .map(|_| read_value(bytes, cursor))
                .collect::<Option<Vec<_>>>()
                .map(Value::Array)
        }
        1 | 5 => {
            let length = take_varint(bytes, cursor)? as usize;
            let slice = bytes.get(*cursor..cursor.checked_add(length)?)?;
            *cursor += length;
            if kind == 1 {
                String::from_utf8(slice.to_vec()).ok().map(Value::String)
            } else {
                serde_json::from_slice(slice).ok()
            }
        }
        6 => take_varint(bytes, cursor).map(Value::from),
        _ => None,
    }
}

/// Header and payload of one client frame.
fn decode(bytes: &[u8]) -> Option<(Vec<Value>, Value)> {
    if bytes.len() < 13 || bytes[0] != 1 {
        return None;
    }
    let length = u32::from_be_bytes(bytes[9..13].try_into().ok()?) as usize;
    if bytes.len() != 13 + length {
        return None;
    }
    let mut cursor = 13;
    let Value::Array(header) = read_value(bytes, &mut cursor)? else {
        return None;
    };
    let payload = read_value(bytes, &mut cursor)?;
    (cursor == bytes.len()).then_some((header, payload))
}

// ---- the fake native server ----

struct Answer {
    reply: Result<Value, Value>,
    fires: Vec<Value>,
    drop: bool,
}

fn ok(payload: Value) -> Answer {
    Answer {
        reply: Ok(payload),
        fires: Vec::new(),
        drop: false,
    }
}

fn fail(message: &str) -> Answer {
    Answer {
        reply: Err(json!({"message": message})),
        fires: Vec::new(),
        drop: false,
    }
}

/// The loaded session document, or the draft one (no messages, a deferred draft).
fn session_payload(session: &str, cwd: &str, draft: bool) -> Value {
    json!({
        "session": {"sessionId": session, "status": "idle", "traceId": "trace-1",
            "workspace": {"workspacePath": cwd, "workspaceIdentity": cwd}},
        "messages": if draft { json!([]) } else { json!([{"id": "m1"}]) },
        "runtime": {"eventSeq": 0, "stateRevision": 1, "pendingRequestIds": [],
            "activeTurnId": null, "activeTurnKind": null},
        "settings": {"model": {"current": {"providerId": "p", "modelId": "m"}},
            "permission": {"mode": "build"}},
    })
}

/// One conversation snapshot frame, the wire shape `queue/frames.rs` accepts.
fn snapshot(session: &str, draft: bool, queued: bool) -> Value {
    let phase = if draft { "draft" } else { "error" };
    let items = if queued { json!([{"queueItemId": "queued-1"}]) } else { json!([]) };
    let topic = format!("conversation/{session}");
    json!({"topic": topic, "subscriptionId": SUB, "kind": "complete", "wireVersion": 3,
        "logicalFrameId": "frame-1", "logicalFrameOrdinal": 1,
        "frame": {"subscriptionId": SUB, "topic": topic, "fromSeq": 0, "toSeq": 7,
            "payload": {"kind": "snapshot", "snapshot": {"seq": 7, "logEpoch": EPOCH,
                "revision": 7, "sessionId": session,
                "control": {"phase": phase, "sessionEnded": false, "activeWorks": [],
                    "apiRetry": null, "stopState": "idle", "canStop": false},
                "queue": {"autoDrain": false, "items": items}}}}})
}

fn answer(shared: &Shared, method: &str, args: &Value) -> Answer {
    let session = args["sessionId"].as_str().unwrap_or_default().to_owned();
    let cwd = args["workspacePath"].as_str().unwrap_or_default().to_owned();
    let counters = &shared.counters;
    let mut state = shared.state.lock().unwrap();
    match method {
        "readSession" => {
            let read_nth = counters.reads.fetch_add(1, Ordering::SeqCst) + 1;
            if shared.scenario.refuse_read_any_at == Some(read_nth) {
                return fail("fixture read refused");
            }
            // Counted from the draft's creation, so the handshake reads do not shift it.
            if state.1 {
                let nth = counters.draft_reads.fetch_add(1, Ordering::SeqCst) + 1;
                if shared.scenario.fail_read_at == Some(nth) {
                    return fail("fixture read refused");
                }
            }
            if !state.0 {
                return fail(RUNTIME_NOT_READY);
            }
            ok(session_payload(&session, &cwd, state.1))
        }
        "subscribeConversationV4" => {
            counters.subscribes.fetch_add(1, Ordering::SeqCst);
            // Subscribing is the lifecycle boundary that restores a cold session.
            state.0 = true;
            Answer {
                reply: Ok(json!({"ack": {"subscriptionId": SUB}})),
                fires: vec![snapshot(&session, state.1, shared.scenario.queue_not_empty)],
                drop: false,
            }
        }
        "resyncConversationV4" => Answer {
            reply: Ok(json!({})),
            fires: vec![snapshot(&session, state.1, shared.scenario.queue_not_empty)],
            drop: false,
        },
        "queryConversationCommandsV4" => {
            ok(json!({"results": [{"key": args["commands"][0], "result": "unknown"}]}))
        }
        "sendConversationCommandV4" => {
            let envelope = args["envelope"].clone();
            counters.sends.fetch_add(1, Ordering::SeqCst);
            counters.sent.lock().unwrap().push(envelope.clone());
            if shared.scenario.drop_on_send {
                return Answer {
                    reply: Ok(Value::Null),
                    fires: Vec::new(),
                    drop: true,
                };
            }
            ok(json!({"commandId": envelope["commandId"], "status": "accepted",
                "result": {"type": "inputAccepted", "inputId": envelope["commandId"],
                    "delivery": envelope["payload"]["requestedDelivery"]}}))
        }
        "sendPrompt" => {
            counters.prompts.fetch_add(1, Ordering::SeqCst);
            *shared.last_input.lock().unwrap() = args["inputId"].as_str().unwrap_or_default().to_owned();
            ok(json!({"accepted": true, "sessionId": session, "turnId": "turn-1"}))
        }
        "readSessionEvents" => {
            let input = shared.last_input.lock().unwrap().clone();
            let events: Vec<Value> = shared
                .scenario
                .turn_event
                .map(|kind| json!({"type": kind, "turnId": "turn-1", "payload": {"inputId": input}}))
                .into_iter()
                .collect();
            ok(json!({"events": events}))
        }
        "createSession" => {
            counters.creates.fetch_add(1, Ordering::SeqCst);
            *state = (true, true);
            ok(session_payload(NEW_SESSION, &cwd, true))
        }
        _ => ok(json!({})),
    }
}

async fn serve_one(stream: tokio::net::TcpStream, shared: Arc<Shared>) {
    let mut head = vec![0; 4096];
    let headers = loop {
        let n = stream.peek(&mut head).await.unwrap_or(0);
        if let Some(end) = head[..n].windows(4).position(|w| w == b"\r\n\r\n") {
            break head[..end + 4].to_vec();
        }
        if n == 0 || n == head.len() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    };
    let text = String::from_utf8_lossy(&headers).to_ascii_lowercase();
    if !text.contains("upgrade: websocket") {
        let mut stream = stream;
        let mut sink = vec![0; headers.len()];
        stream.read_exact(&mut sink).await.unwrap();
        let body = r#"{"capability":"cap-fixture"}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(reply.as_bytes()).await.unwrap();
        return;
    }
    let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
        return;
    };
    if socket.send(frame(200, 0, &Value::Null)).await.is_err() {
        return;
    }
    let mut listener = 0;
    while let Some(Ok(Message::Binary(bytes))) = socket.next().await {
        let Some((header, payload)) = decode(&bytes) else {
            return;
        };
        match header.first().and_then(Value::as_u64) {
            Some(102) => listener = header[1].as_u64().unwrap_or_default(),
            Some(100) => {
                let id = header[1].as_u64().unwrap_or_default();
                let method = header[3].as_str().unwrap_or_default().to_owned();
                let reply = answer(&shared, &method, &payload[0]);
                if reply.drop {
                    return;
                }
                let sent = match reply.reply {
                    Ok(value) => socket.send(frame(201, id, &value)).await,
                    Err(value) => socket.send(frame(202, id, &value)).await,
                };
                if sent.is_err() {
                    return;
                }
                for fire in reply.fires {
                    if socket.send(frame(204, listener, &fire)).await.is_err() {
                        return;
                    }
                }
            }
            _ => {}
        }
    }
}

// ---- the stdio driver and the temporary home ----

/// A temporary home with the human-stop file (HELD is stopped), the lease state directory,
/// the workspace, and the native store with one cold, unloaded session (FREE).
pub struct Fixture {
    _dir: tempfile::TempDir,
    pub home: PathBuf,
    pub cwd: PathBuf,
    pub state: PathBuf,
    pub stops: PathBuf,
}

impl Fixture {
    pub fn new() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let fixture = Fixture {
            home: root.join("home"),
            cwd: root.join("work"),
            state: root.join("leases"),
            stops: root.join("human-stops.json"),
            _dir: dir,
        };
        for path in [&fixture.home, &fixture.cwd, &fixture.state] {
            std::fs::create_dir_all(path).unwrap();
        }
        store_with_held_session(&fixture.stops);
        rust_owned_lease(&fixture.state);
        native_store(&fixture.native_db(), &fixture.cwd);
        fixture
    }

    pub fn server_root(&self) -> PathBuf {
        self.home.join(".zcode/server")
    }

    pub fn native_db(&self) -> PathBuf {
        self.home.join(".zcode/cli/db/db.sqlite")
    }

    pub fn journal(&self) -> herder::application::adapter_lease::Journal {
        Store::new(&self.state, "local", "zcode-official")
            .unwrap()
            .load()
            .unwrap()
    }
}

fn store_with_held_session(path: &Path) {
    let record = |id: &str, active: bool| {
        json!({"harness":"zcode","id":id,"active":active,
            "stop":{"id":"explicit-stop:1","at":"2026-12-22T10:00:00Z","reason":"explicit-stop"},
            "ignoredStopIds":[]})
    };
    let file = json!({"version":1,"sessions":[record(HELD, true), record(FREE, false)]});
    std::fs::write(path, file.to_string()).unwrap();
}

/// A Rust-owned journal at generation 1 in the Active phase, so the Writer reaches its
/// checks and the sends are admitted. The supervisor's capability check marks Active.
fn rust_owned_lease(state: &Path) {
    let store = Store::new(state, "local", "zcode-official").unwrap();
    let journal = store.load().unwrap();
    let stopped = store
        .lifecycle(&journal, || Ok(Step::FreshReader))
        .unwrap();
    let started = store.start(&stopped, Backend::Rust, |_| Ok(())).unwrap();
    store
        .lifecycle(&started, || {
            Ok(Step::Checked {
                capabilities: true,
                exact_read: true,
                subscriptions: 1,
            })
        })
        .unwrap();
}

/// The native store schema of `cold_read`, with FREE as an eligible unloaded session.
fn native_store(path: &Path, cwd: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch(
        "create table session(id,directory,workspace_id,revert,time_deleted,permission,last_outcome,time_updated);
         create table session_input(id,session_id,kind,status,status_reason,promoted_message_id,admitted_sequence,promoted_sequence,time_updated);
         create table turn_usage(session_id,turn_id,user_message_id,status,started_at,completed_at,cancelled_by_user,model_request_count,model_retry_count,tool_call_count);
         create table session_runtime_presence(session_id,owner_id,process_id);
         create table session_target(session_id,target_id,status,active_input_id,active_run_started_at,active_run_last_seen_at);
         create table model_usage(session_id,id,turn_id,status,started_at,completed_at);
         create table tool_usage(session_id,id,turn_id,status,started_at,completed_at);
         create table session_entry(session_id,type,data);
         create table message(session_id,id,sequence,time_created,time_updated,data);
         create table part(session_id,id,message_id,sequence,time_created,time_updated,data);",
    )
    .unwrap();
    db.execute(
        "insert into session values(?1,?2,null,null,null,'{\"mode\":\"build\"}',null,5)",
        [FREE, cwd.to_str().unwrap()],
    )
    .unwrap();
    db.execute(
        "insert into session_entry values(?1,'runtime/model_selection','{\"modelSelection\":{\"providerId\":\"p\",\"modelId\":\"m\"}}')",
        [FREE],
    )
    .unwrap();
}

/// One `sendMessage` request for `session`.
pub fn send_request(session: &str, options: Value) -> Value {
    json!({"jsonrpc":"2.0","id":3,"method":"sendMessage","params":{"id":session,"options":options}})
}

fn call(stdin: &mut ChildStdin, lines: &mut impl Iterator<Item = std::io::Result<String>>, request: Value) -> Value {
    writeln!(stdin, "{request}").unwrap();
    stdin.flush().unwrap();
    let line = lines.next().expect("reply line").expect("utf-8 reply");
    serde_json::from_str(&line).expect("json reply")
}

fn spawn_writer(fixture: &Fixture) -> Child {
    Command::new(env!("CARGO_BIN_EXE_herder_zcode_ahap"))
        .env_clear()
        .env("AHAP_VERSION", "0.1")
        .env("AHAP_HARNESS", "zcode")
        .env("AHAP_ZCODE_TRANSPORT", "official-server")
        .env("HOME", &fixture.home)
        .env("AHAP_ZCODE_CWD", &fixture.cwd)
        .env("AHAP_ZCODE_STATE_DIR", &fixture.state)
        .env("AHAP_ZCODE_LEASE_GENERATION", "1")
        .env("AGENT_HERDER_HUMAN_STOP_STORE", &fixture.stops)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// One binary process: `initialize`, `init`, then each request in order. Returns the
/// `initialize` reply and the replies to the requests. The process exits after them.
pub fn run_writer(fixture: &Fixture, requests: &[Value]) -> (Value, Vec<Value>) {
    let mut child = spawn_writer(fixture);
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let init = call(
        &mut stdin,
        &mut lines,
        json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"harness":"zcode","ahapVersion":"0.1"}}),
    );
    let ready = call(
        &mut stdin,
        &mut lines,
        json!({"jsonrpc":"2.0","id":1,"method":"init","params":{}}),
    );
    assert!(ready.get("error").is_none(), "{ready}");
    let replies = requests
        .iter()
        .map(|request| call(&mut stdin, &mut lines, request.clone()))
        .collect();
    drop(stdin);
    let _ = child.wait();
    (init, replies)
}
