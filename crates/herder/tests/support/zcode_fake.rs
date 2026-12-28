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
    pub running: bool,
    /// A running turn is waiting for human approval.
    pub pending_approval: bool,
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

#[path = "zcode_server.rs"]
mod server;
use server::serve_one;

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
