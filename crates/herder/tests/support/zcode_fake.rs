//! Shared fixture for the ZCode stdio tests. A fake official ZCode server speaks the native
//! frame protocol of `adapters/zcode/connection.rs`: the host capability POST, the
//! authenticated WebSocket, the host keepalive (`200`), RPC replies (`201`/`202`), listener
//! frames (`204`) and conversation snapshots. A `Scenario` picks the session state and the
//! failures. The driver runs the built `herder_zcode_ahap` binary over stdio with a temporary
//! home that holds the human-stop file, the lease journal and the native SQLite store.
#![allow(dead_code)]

use futures_util::{SinkExt, StreamExt};
use herder::application::adapter_lease::Store;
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

#[path = "zcode_frame.rs"]
mod frame;
use frame::{decode, frame};
#[path = "zcode_store.rs"]
mod store;
use store::{native_store, rust_owned_lease, store_input, store_refused_input, store_with_held_session};
pub use store::{index_task, store_history};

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
    /// Restored as an unsent draft (phase `draft`).
    pub cold_draft: bool,
    /// The n-th `readSession` of any kind fails.
    pub refuse_read_any_at: Option<usize>,
    /// The turn event `readSessionEvents` reports for the last sync prompt.
    pub turn_event: Option<&'static str>,
    /// The first `createSession` is refused by the server (202): nothing is created.
    pub refuse_first_create: bool,
    /// The n-th `createSession` is refused the same way.
    pub refuse_create_at: Option<usize>,
    /// The first `createSession` closes the socket without an answer.
    pub drop_first_create: bool,
    /// The real server stores an accepted input a moment after its answer. The fake writes the
    /// session, input and message rows into the native store this long after the answer is sent.
    pub store_inputs_after: Option<Duration>,
    /// Every turn fails at once (a provider refusal): the live session reads as `error`.
    pub failed_turns: bool,
    /// The first `sendConversationCommandV4` is answered `failed` (the model is unavailable):
    /// the real server keeps the input as cancelled and starts nothing.
    pub refuse_first_send: bool,
    /// The failed acknowledgement is not corroborated by a cancelled native input.
    pub omit_refused_input: bool,
    pub refusal_ack: Option<&'static str>,
    /// A native refusal to detach the queue subscription.
    pub refuse_unsubscribe: bool,
    /// The still-empty created session now reports another trace after the first refusal.
    pub changed_draft_trace: bool,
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
    /// Arguments of every `createSession` the server accepted.
    created: Mutex<Vec<Value>>,
    /// Arguments of every `renameTask`.
    renames: Mutex<Vec<Value>>,
    /// Sessions this fake created, with their create arguments. The trace and the directory of
    /// a created session are the ones its create carried.
    drafts: Mutex<Vec<(String, Value)>>,
    /// Created sessions that accepted a command: they are loaded, no longer drafts.
    accepted: Mutex<Vec<String>>,
}

struct Shared {
    scenario: Scenario,
    counters: Arc<Counters>,
    /// The server state directory: `projects.json` lists the registered native projects.
    root: PathBuf,
    /// `(loaded, draft)` of the one session the fake knows about.
    state: Mutex<(bool, bool)>,
    /// The `inputId` of the last sync prompt.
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
            root: server_root.to_path_buf(),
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
    pub fn reads(&self) -> usize { self.counters.reads.load(Ordering::SeqCst) }
    pub fn subscribes(&self) -> usize {
        self.counters.subscribes.load(Ordering::SeqCst)
    }
    pub fn sends(&self) -> usize { self.counters.sends.load(Ordering::SeqCst) }
    pub fn prompts(&self) -> usize { self.counters.prompts.load(Ordering::SeqCst) }
    pub fn creates(&self) -> usize {
        self.counters.creates.load(Ordering::SeqCst)
    }
    /// The envelopes the native server received, in order.
    pub fn sent(&self) -> Vec<Value> {
        self.counters.sent.lock().unwrap().clone()
    }
    /// Arguments of the `createSession` calls the server accepted, in order.
    pub fn created(&self) -> Vec<Value> {
        self.counters.created.lock().unwrap().clone()
    }
    /// Arguments of the `renameTask` calls, in order.
    pub fn renames(&self) -> Vec<Value> {
        self.counters.renames.lock().unwrap().clone()
    }
}

/// Registers the native projects `readTree` returns: `(id, rootPath)` pairs in one host namespace.
pub fn register_projects(server_root: &Path, projects: &[(&str, &str)]) {
    std::fs::create_dir_all(server_root).unwrap();
    let list: Vec<Value> = projects
        .iter()
        .map(|(id, root)| json!({"id": id, "hostId": "host-1", "roots": [{"rootPath": root}]}))
        .collect();
    std::fs::write(
        server_root.join("projects.json"),
        Value::Array(list).to_string(),
    )
    .unwrap();
}

/// `project.readTree`: the registered projects, or none when nothing was registered.
fn project_tree(root: &Path) -> Value {
    let list = std::fs::read_to_string(root.join("projects.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or_else(|| json!([]));
    json!({"projects": list})
}

/// The registered root of a directory as its project spells it: the native tree keeps a trailing
/// slash, and the native snapshot of a session repeats that spelling.
pub fn registered_root(tree: &Value, cwd: &str) -> Option<String> {
    let bare = |path: &str| path.trim_end_matches('/').to_owned();
    tree["projects"].as_array()?.iter().find_map(|project| {
        project["roots"][0]["rootPath"].as_str().filter(|path| bare(path) == bare(cwd)).map(str::to_owned)
    })
}

// ---- the fake native server ----

struct Answer {
    reply: Result<Value, Value>,
    fires: Vec<Value>,
    drop: bool,
    /// Work that starts only once the answer is on the wire.
    after: Option<Box<dyn FnOnce() + Send>>,
}

fn ok(payload: Value) -> Answer {
    Answer {
        reply: Ok(payload),
        fires: Vec::new(),
        drop: false,
        after: None,
    }
}

fn fail(message: &str) -> Answer {
    Answer { reply: Err(json!({"message": message})), ..ok(Value::Null) }
}

/// The loaded session document, or the draft one (no messages, a deferred draft).
fn session_payload(session: &str, cwd: &str, draft: bool) -> Value {
    json!({
        "session": {"sessionId": session, "status": "idle", "traceId": "trace-1",
            "workspace": {"workspacePath": cwd, "workspaceIdentity": match cwd.trim_end_matches('/') { "" => "/", bare => bare }}},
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
    let items = if queued {
        json!([{"queueItemId": "queued-1"}])
    } else {
        json!([])
    };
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

fn accepted_input(envelope: &Value, delivery: &Value) -> Answer {
    ok(json!({"commandId": envelope["commandId"], "status": "accepted",
        "result": {"type": "inputAccepted", "inputId": envelope["commandId"],
            "delivery": delivery}}))
}

fn answer(shared: &Shared, method: &str, args: &Value) -> Answer {
    let session = args["sessionId"].as_str().unwrap_or_default().to_owned();
    let cwd = args["workspacePath"].as_str().unwrap_or_default().to_owned();
    let root = registered_root(&project_tree(&shared.root), &cwd).unwrap_or_else(|| cwd.clone());
    let counters = &shared.counters;
    let mut state = shared.state.lock().unwrap();
    let created = counters
        .drafts.lock().unwrap().iter()
        .find(|(s, _)| s == &session)
        .map(|(_, a)| a.clone());
    // The native session keeps the directory it was created in, whatever the request names.
    let home = created.as_ref().map_or(&cwd, |_| &root).to_owned();
    let draft = state.1 || (created.is_some() && !counters.accepted.lock().unwrap().contains(&session));
    match method {
        "readTree" => ok(project_tree(&shared.root)),
        "loadMcpFromUserDirectory" => ok(json!({"servers": []})),
        "getView" => ok(json!({"providers": [{"providerId": "prov", "models": [{"modelId": "glm", "config": {"optionSpecs": {"reasoningLevel": {"values": ["low", "high"]}}}}]}]})),
        "renameTask" => {
            counters.renames.lock().unwrap().push(args.clone());
            ok(json!({}))
        }
        "readSession" => {
            let trace = created.as_ref().map(|a| a["sessionTraceId"].clone());
            let nth = counters.reads.fetch_add(1, Ordering::SeqCst) + 1;
            if shared.scenario.refuse_read_any_at == Some(nth) {
                return fail("fixture read refused");
            }
            // Counted from the draft's creation, so the handshake reads do not shift it.
            if draft {
                let nth = counters.draft_reads.fetch_add(1, Ordering::SeqCst) + 1;
                if shared.scenario.fail_read_at == Some(nth) {
                    return fail("fixture read refused");
                }
            }
            // Observed on 4.1.2: a live session is found by the workspace key it was created with.
            if !state.0 || created.as_ref().is_some_and(|a| a["workspaceKey"] != args["workspaceKey"]) {
                return fail(RUNTIME_NOT_READY);
            }
            let mut payload = session_payload(&session, &root, draft);
            if let Some(trace) = trace {
                payload["session"]["traceId"] = if shared.scenario.changed_draft_trace && counters.sends.load(Ordering::SeqCst) != 0 {
                    json!("changed-trace")
                } else { trace };
            }
            if shared.scenario.failed_turns && !draft {
                payload["session"]["status"] = json!("error");
            }
            ok(payload)
        }
        "subscribeConversationV4" => {
            counters.subscribes.fetch_add(1, Ordering::SeqCst);
            // Subscribing is the lifecycle boundary that restores a cold session.
            state.0 = true;
            Answer {
                reply: Ok(json!({"ack": {"subscriptionId": SUB}})),
                fires: vec![snapshot(&session, draft, shared.scenario.queue_not_empty)],
                drop: false,
                after: None,
            }
        }
        "resyncConversationV4" => Answer {
            reply: Ok(json!({})),
            fires: vec![snapshot(&session, draft, shared.scenario.queue_not_empty)],
            drop: false,
            after: None,
        },
        "queryConversationCommandsV4" => {
            ok(json!({"results": [{"key": args["commands"][0], "result": "unknown"}]}))
        }
        "sendConversationCommandV4" => {
            let envelope = args["envelope"].clone();
            let nth = counters.sends.fetch_add(1, Ordering::SeqCst) + 1;
            counters.sent.lock().unwrap().push(envelope.clone());
            if shared.scenario.refuse_first_send && nth == 1 {
                let native = shared.root.parent().unwrap().join("cli/db/db.sqlite");
                if !shared.scenario.omit_refused_input {
                    store_refused_input(&native, &session, &home, &envelope);
                }
                let mut ack = json!({"commandId": envelope["commandId"], "status": "failed",
                    "reasonCode": "modelUnavailable", "message": "no such model", "revisionAtDecision": 21});
                if let Some(fields) = shared.scenario.refusal_ack {
                    let fields: serde_json::Value = serde_json::from_str(fields).unwrap();
                    ack.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
                }
                return ok(ack);
            }
            counters.accepted.lock().unwrap().push(session.clone());
            if let Some(delay) = shared.scenario.store_inputs_after {
                let native = shared.root.parent().unwrap().join("cli/db/db.sqlite");
                return Answer {
                    after: Some(Box::new(move || {
                        std::thread::sleep(delay);
                        store_input(&native, &session, &home, &envelope);
                    })),
                    ..accepted_input(&args["envelope"], &json!("startNow"))
                };
            }
            if shared.scenario.drop_on_send {
                return Answer {
                    reply: Ok(Value::Null),
                    fires: Vec::new(),
                    drop: true,
                    after: None,
                };
            }
            accepted_input(&envelope, &envelope["payload"]["requestedDelivery"])
        }
        "unsubscribeConversationV4" if shared.scenario.refuse_unsubscribe => fail("fixture unsubscribe refused"),
        "sendPrompt" => {
            counters.prompts.fetch_add(1, Ordering::SeqCst);
            *shared.last_input.lock().unwrap() =
                args["inputId"].as_str().unwrap_or_default().to_owned();
            ok(json!({"accepted": true, "sessionId": session, "turnId": "turn-1"}))
        }
        "readSessionEvents" => {
            let input = shared.last_input.lock().unwrap().clone();
            let turn = shared.scenario.turn_event.map(
                |kind| json!({"type": kind, "turnId": "turn-1", "payload": {"inputId": input}}),
            );
            ok(json!({"events": turn.into_iter().collect::<Vec<_>>()}))
        }
        "createSession" => {
            let nth = counters.creates.fetch_add(1, Ordering::SeqCst) + 1;
            if shared.scenario.drop_first_create && nth == 1 {
                return Answer {
                    reply: Ok(Value::Null),
                    fires: Vec::new(),
                    drop: true,
                    after: None,
                };
            }
            if shared.scenario.refuse_first_create && nth == 1 || shared.scenario.refuse_create_at == Some(nth) {
                return fail("fixture create refused");
            }
            // The real server refuses a create without its native project (202, nothing created).
            if args.get("projectId").is_none() {
                return fail("project.remote-project-required");
            }
            // It also compares the path with the registered root literally, slash included.
            if registered_root(&project_tree(&shared.root), &cwd).as_ref() != Some(&cwd) {
                return fail("project.cwd-not-in-roots");
            }
            let mut accepted = counters.created.lock().unwrap();
            let sid = match accepted.len() {
                0 => NEW_SESSION.to_owned(),
                n => format!("{NEW_SESSION}-{}", n + 1),
            };
            accepted.push(args.clone());
            drop(accepted);
            counters.drafts.lock().unwrap().push((sid.clone(), args.clone()));
            state.0 = true;
            let mut payload = session_payload(&sid, &cwd, true);
            payload["session"]["traceId"] = args["sessionTraceId"].clone();
            ok(payload)
        }
        // Observed on 4.1.2: a session that is not loaded has no message read.
        "readSessionMessages" if !state.0 => fail("Session is not active: fixture"),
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
                if let Some(work) = reply.after {
                    std::thread::spawn(work);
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
        Fixture::in_dir(tempfile::tempdir().unwrap())
    }

    /// The owner accepts only a profile whose whole path is private, so its test picks the root.
    pub fn in_dir(dir: tempfile::TempDir) -> Fixture {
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

/// One `sendMessage` request for `session`.
pub fn send_request(session: &str, options: Value) -> Value {
    json!({"jsonrpc":"2.0","id":3,"method":"sendMessage","params":{"id":session,"options":options}})
}

fn call(
    stdin: &mut ChildStdin,
    lines: &mut impl Iterator<Item = std::io::Result<String>>,
    request: Value,
) -> Value {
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
