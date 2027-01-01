//! The search-by-meaning worker runs in the real herder-http even when the
//! production (native adapter) claim is refused, as on server-100, and only one
//! of several processes sharing an activation file sends requests.
//! Loopback fakes only: a synthetic session, a fake model and a fake Qdrant.
#![cfg(target_os = "linux")]
#[path = "../../../herder/tests/support/owner_state.rs"]
mod owner_state;
use herder::{
    application::{
        adapter_lease::Store,
        scoped_stop::registration::{BoundedSessionProbe, RegistrationRequest},
        target_gate::acquire_pinned,
    },
    auth::identity::{
        Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource, VerifiedPrincipal,
    },
    domain::{
        adapter::{SessionActivity, SessionSnapshot},
        address::{InstanceRef, NodeRef, SessionAddress},
    },
    local_owner::scoped_profile,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const COLLECTION: &str = "agent_herder_sessions_v1_qwen1024_v1";
const MODEL: &str = "qwen3-embedding-fast-1024-v1";
const DIMENSIONS: usize = 1024;
const PRINCIPAL: &str = "test-owner";
const NODE: &str = "http-node";
const NATIVE: &str = "synthetic-worker-lock-session";

// Answers every JSON-RPC request; the panel is not under test here.
const FAKE_CODEX: &str = r#"#!/usr/bin/python3 -I
import json, os, sys
for line in sys.stdin:
    try:
        request = json.loads(line)
    except ValueError:
        continue
    if 'id' not in request:
        continue
    reply = {'id': request['id']}
    if request.get('method') == 'initialize':
        reply['result'] = {'codexHome': os.environ.get('CODEX_HOME', '')}
    else:
        reply['result'] = {'data': [], 'nextCursor': None}
    print(json.dumps(reply), flush=True)
"#;

fn private(path: &Path, value: &str) {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    file.write_all(value.as_bytes()).unwrap();
}

fn private_dir(path: &Path) {
    fs::create_dir(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

struct Probe(InstanceRef);
impl BoundedSessionProbe for Probe {
    fn instance(&self) -> &InstanceRef {
        &self.0
    }
    fn harness(&self) -> &str {
        "codex"
    }
    fn probe_session(&self, native: &str) -> Result<SessionSnapshot, ()> {
        Ok(SessionSnapshot {
            address: SessionAddress {
                instance: self.0.clone(),
                native_session_id: native.into(),
            },
            human_stop: false,
            activity: SessionActivity::Idle,
            capabilities: vec![],
        })
    }
}

/// A shared folder with the switched-on activation file, as on server-100.
pub(super) struct Shared {
    _dir: tempfile::TempDir,
    root: PathBuf,
}
impl Shared {
    pub(super) fn new() -> Self {
        let parent = fs::canonicalize(std::env::var_os("HOME").unwrap()).unwrap();
        let dir = tempfile::Builder::new()
            .prefix("rag-lock-")
            .tempdir_in(parent)
            .unwrap();
        let root = dir.path().to_path_buf();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(root.join("excluded")).unwrap();
        let state = root.join("rag");
        private_dir(&state);
        private(
            &state.join("rag.json"),
            &json!({"options":{"enabled":true,"harnesses":{"codex":true}}}).to_string(),
        );
        private(&state.join("rag.json.qwen1024-v1"), &json!({
            "options":{"enabled":true,"harnesses":{"codex":true},"excludedFolders":[root.join("excluded")]},
            "qwen_activation":{"collection":COLLECTION,"model":MODEL,"dimensions":DIMENSIONS,"verified":true,
                "indexing_budget":{"requests_per_second":10,"texts_per_request":16}}}).to_string());
        Self { _dir: dir, root }
    }
    fn state(&self) -> PathBuf {
        self.root.join("rag/rag.json")
    }
    pub(super) fn lock(&self) -> PathBuf {
        self.root.join("rag/rag.json.worker.lock")
    }
}

/// One owner home: a registered synthetic Codex session with word-index text,
/// and an adapter journal that requires reconciliation, so the production
/// claim is refused at start.
pub(super) fn owner_home(shared: &Shared, name: &str, text: &str) -> PathBuf {
    let home = shared.root.join(name);
    private_dir(&home);
    let db = home.join("state.db");
    let gate = home.join("gate");
    owner_state::create(&db, &gate);
    {
        let metadata = fs::metadata(&gate).unwrap();
        let guard = acquire_pinned(&gate, metadata.dev(), metadata.ino()).unwrap();
        herder::store::Writer::open_file(&db)
            .unwrap()
            .migrate_search_v4(&guard)
            .unwrap();
        herder::store::Writer::open_file(&db)
            .unwrap()
            .migrate_search_v5(&guard)
            .unwrap();
    }
    let fake = home.join("codex");
    fs::write(&fake, FAKE_CODEX).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    let profile = home.join("owner.json");
    private(
        &profile,
        &json!({
            "database": db, "gate": gate, "generation": owner_state::GENERATION,
            "owner": {"kind":"codex", "principal":PRINCIPAL, "node":NODE, "instance":name,
                "code_home":home, "cwd":home, "executable":fake, "ahap_script":fake,
                "ahap_env":{"AHAP_CODEX_BIN":fake, "CODEX_HOME":home, "AHAP_CODEX_CWD":home}}
        })
        .to_string(),
    );
    let instance = InstanceRef {
        node: NodeRef(NODE.into()),
        instance_id: name.into(),
    };
    let principal = PrincipalId(PRINCIPAL.into());
    let identity = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: principal.clone(),
        }),
        None,
    );
    let grants = [Grant {
        principal,
        resource: PrivateResource::Resource(format!(
            "instance:{}",
            serde_json::to_string(&instance).unwrap()
        )),
        action: Action::Write,
    }];
    scoped_profile::open_owner(&profile)
        .unwrap()
        .authority
        .register_existing(
            &identity,
            &grants,
            &Probe(instance.clone()),
            RegistrationRequest {
                native_session_id: NATIVE,
                workspace: None,
                request_key: "synthetic-registration",
                now: "2026-01-01T00:00:00Z",
                wait: Duration::ZERO,
            },
        )
        .unwrap();
    let key = serde_json::to_string(&SessionAddress {
        instance,
        native_session_id: NATIVE.into(),
    })
    .unwrap();
    let message = herder::search::messages::IndexedMessage {
        message_id: "m1".into(),
        message_no: 1,
        role: "user".into(),
        text: text.into(),
        finished_at: None,
        timestamp_ms: Some(1_767_225_600_000),
        is_final: false,
    };
    let mut writer = rusqlite::Connection::open(&db).unwrap();
    writer.busy_timeout(Duration::from_secs(10)).unwrap();
    writer
        .create_scalar_function(
            "herder_writer_version",
            0,
            rusqlite::functions::FunctionFlags::SQLITE_UTF8
                | rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC,
            |_| Ok(5),
        )
        .unwrap();
    herder::search::messages::upsert_complete_messages(&mut writer, &key, &[message]).unwrap();
    // The adapter generation server-100 refuses: an unreconciled pending send.
    let autopilot = home.join("autopilot");
    private_dir(&autopilot);
    fs::write(
        autopilot.join("unfinished-sessions.json"),
        r#"{"version":1,"sessions":[]}"#,
    )
    .unwrap();
    let store = Store::new(&autopilot, NODE, name).unwrap();
    let mut journal = serde_json::to_value(store.load().unwrap()).unwrap();
    journal["phase"] = json!("Active");
    journal["generation"] = json!(1);
    journal["pending"] = json!("fixture-unreconciled-send");
    fs::write(autopilot.join(store.journal_name()), journal.to_string()).unwrap();
    home
}

fn request(stream: &mut TcpStream) -> Option<(String, Value)> {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let first = line.trim_end().to_owned();
    let mut length = 0;
    loop {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if line == "\r\n" {
            break;
        }
        if let Some((key, value)) = line.split_once(':')
            && key.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some((
        first,
        if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).ok()?
        },
    ))
}

fn respond(stream: &mut TcpStream, status: &str, body: Value) {
    let body = body.to_string();
    let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{body}", body.len());
}

/// A loopback fake of the shared model and Qdrant for one process; counts
/// every request it receives.
pub(super) struct Services {
    qdrant: String,
    model: String,
    pub(super) requests: Arc<AtomicUsize>,
    pub(super) model_requests: Arc<AtomicUsize>,
    pub(super) points: Arc<Mutex<BTreeMap<String, Value>>>,
    done: Arc<AtomicBool>,
}
impl Drop for Services {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
    }
}

fn serve(
    listener: TcpListener,
    done: Arc<AtomicBool>,
    mut handle: impl FnMut(&mut TcpStream, String, Value) + Send + 'static,
) {
    listener.set_nonblocking(true).unwrap();
    thread::spawn(move || {
        while !done.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    if let Some((line, body)) = request(&mut stream) {
                        handle(&mut stream, line, body);
                    }
                }
                Err(_) => thread::sleep(Duration::from_millis(5)),
            }
        }
    });
}

pub(super) fn services() -> Services {
    let qdrant = TcpListener::bind("127.0.0.1:0").unwrap();
    let model = TcpListener::bind("127.0.0.1:0").unwrap();
    let out = Services {
        qdrant: format!("http://{}", qdrant.local_addr().unwrap()),
        model: format!("http://{}/v1/embeddings", model.local_addr().unwrap()),
        requests: Arc::new(AtomicUsize::new(0)),
        model_requests: Arc::new(AtomicUsize::new(0)),
        points: Arc::new(Mutex::new(BTreeMap::new())),
        done: Arc::new(AtomicBool::new(false)),
    };
    let (requests, points) = (out.requests.clone(), out.points.clone());
    serve(qdrant, out.done.clone(), move |stream, line, body| {
        requests.fetch_add(1, Ordering::SeqCst);
        let collection = format!("/collections/{COLLECTION}");
        let mut data = points.lock().unwrap();
        if line == format!("GET {collection} HTTP/1.1") {
            respond(
                stream,
                "200 OK",
                json!({"status":"ok","result":{"config":{"params":{"vectors":{"size":DIMENSIONS,"distance":"Cosine"}}}}}),
            );
        } else if line == format!("POST {collection}/points/count HTTP/1.1") {
            let must = body["filter"]["must"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let count = data
                .values()
                .filter(|row| {
                    must.iter().all(|m| {
                        row["payload"][m["key"].as_str().unwrap_or("")] == m["match"]["value"]
                    })
                })
                .count();
            respond(
                stream,
                "200 OK",
                json!({"status":"ok","result":{"count":count}}),
            );
        } else if line == format!("POST {collection}/points?consistency=all HTTP/1.1") {
            let found: Vec<_> = body["ids"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .filter_map(|id| {
                    data.get(id.as_str()?)
                        .map(|r| json!({"id":r["id"],"payload":r["payload"]}))
                })
                .collect();
            respond(stream, "200 OK", json!({"status":"ok","result":found}));
        } else if line == format!("PUT {collection}/points?wait=true HTTP/1.1") {
            for row in body["points"].as_array().cloned().unwrap_or_default() {
                data.insert(row["id"].as_str().unwrap_or_default().into(), row);
            }
            respond(
                stream,
                "200 OK",
                json!({"status":"ok","result":{"status":"completed"}}),
            );
        } else if line == format!("POST {collection}/points/delete?wait=true HTTP/1.1") {
            for id in body["points"].as_array().cloned().unwrap_or_default() {
                data.remove(id.as_str().unwrap_or_default());
            }
            respond(
                stream,
                "200 OK",
                json!({"status":"ok","result":{"status":"completed"}}),
            );
        } else {
            respond(
                stream,
                "404 Not Found",
                json!({"status":"error","unexpected":line}),
            );
        }
    });
    let requests = out.requests.clone();
    let model_requests = out.model_requests.clone();
    serve(model, out.done.clone(), move |stream, _, body| {
        requests.fetch_add(1, Ordering::SeqCst);
        model_requests.fetch_add(1, Ordering::SeqCst);
        let inputs = body["input"].as_array().cloned().unwrap_or_default();
        let data: Vec<_> = (0..inputs.len())
            .map(|i| json!({"index":i,"embedding":vec![0.25f32;DIMENSIONS]}))
            .collect();
        respond(stream, "200 OK", json!({"model":MODEL,"data":data}));
    });
    out
}

pub(super) struct Herder {
    pub(super) child: Child,
    addr: String,
    pub(super) log: Arc<Mutex<Vec<String>>>,
}
impl Drop for Herder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Herder {
    pub(super) fn start(
        mut command: Command,
        shared: &Shared,
        home: &Path,
        services: &Services,
        virtual_clock: bool,
    ) -> Self {
        let mut child = command
            .env_clear()
            .current_dir(home)
            .env("HOME", home)
            .env("PATH", "/usr/bin:/bin")
            .env("AGENT_HERDER_AUTOPILOT_STATE_DIR", home.join("autopilot"))
            .env("AGENT_HERDER_RAG_STATE", shared.state())
            .env(
                "AGENT_HERDER_INDEXING_SETTINGS",
                shared.root.join("rag/indexing-settings.json"),
            )
            .env("AGENT_HERDER_EMBEDDING_TOKEN", "synthetic-embedding-token")
            .env("AGENT_HERDER_QDRANT_URL", &services.qdrant)
            .env("AGENT_HERDER_EMBEDDING_URL", &services.model)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if virtual_clock {
            child
                .stdin
                .as_mut()
                .expect("fixture clock stdin")
                .write_all(b"rag-fixture-clock-v1\n")
                .unwrap();
        }
        let log = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = std::sync::mpsc::channel();
        let (lines, stderr) = (log.clone(), child.stderr.take().unwrap());
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Some(addr) = line.strip_prefix("herder-http: listening on ") {
                    let _ = tx.send(addr.trim().to_owned());
                }
                lines.lock().unwrap().push(line);
            }
        });
        let addr = rx
            .recv_timeout(Duration::from_secs(60))
            .unwrap_or_else(|_| panic!("herder-http did not listen: {:?}", log.lock().unwrap()));
        Self { child, addr, log }
    }
    pub(super) fn assert_claim_refused(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if self.log.lock().unwrap().iter().any(|l| {
                l.contains("Rust owner not claimed") && l.contains("requires reconciliation")
            }) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!(
            "production claim was not refused: {:?}",
            self.log.lock().unwrap()
        );
    }
    async fn settings(&self) -> Value {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let response = client
            .get(format!("http://{}/api/rag/settings", self.addr))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        response.json::<Value>().await.unwrap()
    }
    pub(super) async fn status(&self) -> Value {
        self.settings().await["run"]["status"].clone()
    }
    pub(super) async fn assert_waiting_for_quiet(&self, services: &Services, limit: Duration) {
        let deadline = Instant::now() + limit;
        loop {
            let view = self.settings().await;
            if view["coverage"]["waiting_reasons"]["RAG source quiet period"]
                .as_u64()
                .unwrap_or(0)
                > 0
            {
                assert_eq!(
                    services.model_requests.load(Ordering::SeqCst),
                    0,
                    "model was called before the quiet period"
                );
                assert!(
                    services.points.lock().unwrap().is_empty(),
                    "a point was written before the quiet period"
                );
                return;
            }
            assert!(
                Instant::now() < deadline,
                "worker did not observe its source: {view:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}
