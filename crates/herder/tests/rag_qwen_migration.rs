//! Loopback-only tests of the shared RAG source and index with synthetic owner sources.
#![cfg(unix)]
#[path = "support/owner_state.rs"]
mod owner_state;
use herder::{
    application::scoped_stop::registration::{BoundedSessionProbe, RegistrationRequest},
    auth::identity::{
        Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource, VerifiedPrincipal,
    },
    domain::{
        adapter::{SessionActivity, SessionSnapshot},
        address::{InstanceRef, NodeRef, SessionAddress},
    },
    local_owner::scoped_profile,
};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output},
    thread,
    time::Duration,
};
const COLLECTION: &str = "agent_herder_sessions_v1_qwen1024_v1";
const MODEL: &str = "qwen3-embedding-fast-1024-v1";
const DIMENSIONS: usize = 1024;
const NATIVE: &str = "synthetic-qwen-session";
const TEXT: &str = "Synthetic fixture message, no real transcript content.";
const PRINCIPAL: &str = "fixture-principal";
const NODE: &str = "fixture-node";
const INSTANCE: &str = "fixture-instance";

fn private(path: &Path, value: &str) {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    f.write_all(value.as_bytes()).unwrap();
}
struct Probe {
    instance: InstanceRef,
    harness: String,
}
impl BoundedSessionProbe for Probe {
    fn instance(&self) -> &InstanceRef {
        &self.instance
    }
    fn harness(&self) -> &str {
        &self.harness
    }
    fn probe_session(&self, native: &str) -> Result<SessionSnapshot, ()> {
        Ok(SessionSnapshot {
            address: SessionAddress {
                instance: self.instance.clone(),
                native_session_id: native.into(),
            },
            human_stop: false,
            activity: SessionActivity::Idle,
            capabilities: vec![],
        })
    }
}
struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    source: PathBuf,
    project: PathBuf,
    deny: PathBuf,
    state: PathBuf,
    profile: PathBuf,
    session_ref: Option<String>,
    harness: String,
}
impl Fixture {
    fn new(harness: &str) -> Self {
        Self::with_registration(harness, true)
    }
    fn with_registration(harness: &str, register: bool) -> Self {
        // Trusted-launch profiles reject replaceable /tmp ancestors. This is a
        // fresh test-owned directory under the current HOME, not native data.
        let parent = fs::canonicalize(std::env::var_os("HOME").unwrap()).unwrap();
        let dir = tempfile::Builder::new()
            .prefix("rag-synthetic-")
            .tempdir_in(parent)
            .unwrap();
        let home = dir.path().to_path_buf();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        let project = home.join("approved");
        let deny = home.join("excluded");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&deny).unwrap();
        let profile = home.join("owner.json");
        let db = home.join("authority.db");
        let gate = home.join("gate");
        owner_state::create(&db, &gate);
        let caps = herder::adapters::profiles::profile(harness);
        let mut owner = json!({"kind":harness,"principal":PRINCIPAL,"node":NODE,"instance":INSTANCE,"executable":fs::canonicalize("/usr/bin/true").unwrap(),"code_home":home,"cwd":project});
        if caps.http_binding {
            owner["ahap_base_url"] = json!("http://127.0.0.1:1");
        }
        private(
            &profile,
            &json!({"database":db,"gate":gate,"generation":owner_state::GENERATION,"owner":owner})
                .to_string(),
        );
        let opened = scoped_profile::open_owner(&profile).unwrap();
        let principal = PrincipalId(PRINCIPAL.into());
        let identity = ConnectionIdentity::new(
            Caller::Principal(VerifiedPrincipal {
                id: principal.clone(),
            }),
            None,
        );
        let instance = InstanceRef {
            node: NodeRef(NODE.into()),
            instance_id: INSTANCE.into(),
        };
        let grants = [Grant {
            principal,
            resource: PrivateResource::Resource(format!(
                "instance:{}",
                serde_json::to_string(&instance).unwrap()
            )),
            action: Action::Write,
        }];
        let session_ref = register.then(|| opened
            .authority
            .register_existing(
                &identity,
                &grants,
                &Probe {
                    instance,
                    harness: harness.into(),
                },
                RegistrationRequest {
                    native_session_id: NATIVE,
                    workspace: None,
                    request_key: "synthetic-registration",
                    now: "2026-01-01T00:00:00Z",
                    wait: std::time::Duration::ZERO,
                },
            )
            .unwrap().session_ref);
        let source = if caps.rollout {
            home.join("sessions/fixture.jsonl")
        } else {
            home.join(caps.sqlite.unwrap().1)
        };
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        if caps.rollout {
            private(
                &source,
                &format!(
                    "{}\n{}\n",
                    json!({"type":"session_meta","payload":{"id":NATIVE,"title":"synthetic","cwd":project}}),
                    json!({"type":"response_item","timestamp":"2026-01-01T00:00:00Z","payload":{"type":"message","role":"user","content":[{"text":TEXT}]}})
                ),
            );
            let metadata = rusqlite::Connection::open(home.join("state_5.sqlite")).unwrap();
            metadata
                .execute_batch(
                    "CREATE TABLE threads(id TEXT PRIMARY KEY,rollout_path TEXT,cwd TEXT)",
                )
                .unwrap();
            metadata
                .execute(
                    "INSERT INTO threads VALUES(?1,?2,?3)",
                    rusqlite::params![NATIVE, source.to_str().unwrap(), project.to_str().unwrap()],
                )
                .unwrap();
        } else {
            let conn = rusqlite::Connection::open(&source).unwrap();
            conn.execute_batch("CREATE TABLE session(id TEXT,title TEXT,directory TEXT);CREATE TABLE message(id TEXT,session_id TEXT,data TEXT,time_created INT,time_updated INT);CREATE TABLE part(id TEXT,session_id TEXT,message_id TEXT,data TEXT,time_created INT);").unwrap();
            conn.execute(
                "INSERT INTO session VALUES(?1,'synthetic',?2)",
                rusqlite::params![NATIVE, project.to_str().unwrap()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO session VALUES('other','excluded',?1)",
                [deny.to_str().unwrap()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO message VALUES('m',?1,'{\"role\":\"user\"}',1,1)",
                [NATIVE],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO part VALUES('p',?1,'m',?2,1)",
                rusqlite::params![NATIVE, json!({"type":"text","text":TEXT}).to_string()],
            )
            .unwrap();
        }
        let state = home.join("legacy.json");
        private(&state,&json!({"options":{"enabled":true,"harnesses":{(harness):true}},"checkpoints":{"legacy":123}}).to_string());
        private(&home.join("legacy.json.qwen1024-v1"),
            &json!({"options":{"enabled":true,"harnesses":{(harness):true},"excludedFolders":[deny]},
                    "qwen_activation":{"collection":COLLECTION,"model":MODEL,
                                       "dimensions":DIMENSIONS,"verified":true,
                                       "indexing_budget":{"requests_per_second":10,"texts_per_request":16}}}).to_string());
        Self {
            _dir: dir,
            home,
            source,
            project,
            deny,
            state,
            profile,
            session_ref,
            harness: harness.into(),
        }
    }
    fn cli_for(&self, profile: &Path, harness: &str, source: &str) -> Command {
        // No production manual index binary: this integration-test executable
        // alone owns an isolated child with env-scoped synthetic services.
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .env_clear()
            .env("HOME", &self.home)
            .env("AGENT_HERDER_RAG_STATE", &self.state)
            .env(
                "AGENT_HERDER_INDEXING_SETTINGS",
                self.home.join("indexing.json"),
            )
            .env("AGENT_HERDER_EMBEDDING_TOKEN", "synthetic-embedding-token")
            .env("AGENT_HERDER_QDRANT_URL", "http://127.0.0.1:1")
            .env(
                "AGENT_HERDER_EMBEDDING_URL",
                "http://127.0.0.1:1/v1/embeddings",
            )
            .env("RAG_SYNTHETIC_INDEX_CHILD", "1")
            .env("RAG_SYNTHETIC_OWNER_PROFILE", profile)
            .env("RAG_SYNTHETIC_HARNESS", harness)
            .env("RAG_SYNTHETIC_SOURCE", source)
            .args(["--exact", "synthetic_index_child", "--nocapture"]);
        command
    }
    fn cli(&self) -> Command {
        self.cli_for(&self.profile, &self.harness, NATIVE)
    }
    fn revoke_registration_proof(&self) {
        let opened = scoped_profile::open_owner(&self.profile).unwrap();
        let (_guard, mut writer) = opened.authority.lock_bounded(Duration::from_secs(1)).unwrap();
        // In the disposable test authority, remove precisely the durable
        // registration receipt. The native session and binding remain, but
        // the canonical word-search membership proof is now absent.
        let removed = writer.connection_mut().execute(
            "DELETE FROM intents WHERE principal=?1 AND payload_hash LIKE 'register-v1:%' AND json_extract(native_receipt,'$.session_ref')=?2",
            rusqlite::params![PRINCIPAL, self.session_ref.as_ref().unwrap()],
        ).unwrap();
        assert_eq!(removed, 1);
    }
}
/// Isolated fixture process exercises the exact shared parser and bounded index,
/// never an independent operator entrypoint. Normal test discovery is inert.
#[test]
fn synthetic_index_child() {
    if !matches!(std::env::var("RAG_SYNTHETIC_INDEX_CHILD").as_deref(), Ok("1")) {
        return;
    }
    use herder::rag::{VectorIndex, background::{Budget, Limiter}, indexing, scope::IndexScope, source};
    let result = (|| -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        let home = PathBuf::from(std::env::var_os("HOME").ok_or("missing fixture HOME")?);
        let profile = PathBuf::from(std::env::var_os("RAG_SYNTHETIC_OWNER_PROFILE").ok_or("missing fixture owner")?);
        let harness = std::env::var("RAG_SYNTHETIC_HARNESS")?;
        let source_id = std::env::var("RAG_SYNTHETIC_SOURCE")?;
        if profile.parent() != Some(home.as_path())
            || !home.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("rag-synthetic-")) {
            return Err("synthetic fixture only".into());
        }
        if !indexing::enabled(&harness) {
            return Err("indexing paused".into());
        }
        let scope = IndexScope::for_owner_profile(profile)?;
        let permit = scope.authorize(&harness, &source_id)?;
        let transcript = source::read(&permit)?;
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let count = runtime.block_on(async {
            let mut limiter = Limiter::new(Budget::configured().ok_or("indexing budget unavailable")?);
            let vector = VectorIndex::configured().ok_or("embedding settings unavailable")?;
            let document = indexing::Document {
                harness: permit.harness(), source: permit.source(), id: &transcript.id,
                title: &transcript.title, directory: &transcript.cwd,
            };
            vector.index_with_budget(&permit, &document, transcript.messages, &mut limiter).await
        })?;
        Ok(json!({"harness":harness,"session_id":transcript.id,"indexed":count}))
    })();
    match result {
        Ok(value) => {
            println!("\n{value}");
            std::io::stdout().flush().unwrap();
            std::process::exit(0);
        }
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

fn child_json(output: &Output) -> Value {
    String::from_utf8_lossy(&output.stdout).lines()
        .find_map(|line| serde_json::from_str::<Value>(line).ok())
        .expect("synthetic indexing result")
}

fn assert_failure(output: Output, reason: &str) {
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(reason),
        "expected {reason}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
#[test]
fn unregistered_revoked_or_wrong_profile_denied_before_source_body() {
    // Owner-local unregistered history may be eligible for dated word
    // search; it does not grant the registered-only semantic source permit.
    let f = Fixture::with_registration("codex", false);
    fs::write(&f.source, b"not a transcript").unwrap();
    assert_failure(f.cli().output().unwrap(), "RAG scope denied");

    let f = Fixture::new("codex");
    f.revoke_registration_proof();
    fs::write(&f.source, b"not a transcript").unwrap();
    assert_failure(f.cli().output().unwrap(), "RAG scope denied");

    let f = Fixture::new("codex");
    fs::write(&f.source, b"not a transcript").unwrap();
    let settings = f.home.join("legacy.json.qwen1024-v1");
    let mut config: Value = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
    config["options"]["harnesses"]["opencode"] = json!(true);
    fs::write(settings, config.to_string()).unwrap();
    assert_failure(f.cli_for(&f.profile, "opencode", NATIVE).output().unwrap(), "RAG scope denied");
    let mut profile: Value = serde_json::from_slice(&fs::read(&f.profile).unwrap()).unwrap();
    profile["owner"]["principal"] = json!("unregistered-fixture-principal");
    fs::write(&f.profile, profile.to_string()).unwrap();
    assert_failure(f.cli().output().unwrap(), "RAG scope denied");
}
#[test]
fn legacy_manifest_cannot_replace_the_explicit_owner_profile() {
    let f = Fixture::new("codex");
    let legacy = f.home.join("scope.json");
    private(&legacy, "{}");
    let output = f.cli_for(&f.home.join("absent-profile.json"), "codex", NATIVE)
        .env("AGENT_HERDER_RAG_SCOPE_FILE", legacy).output().unwrap();
    assert_failure(output, "RAG path not verified");
}
#[test]
fn wrong_header_id_and_symlink_are_denied_before_body() {
    let f = Fixture::new("codex");
    let mut bytes = format!(
        "{}\n",
        json!({"type":"session_meta","payload":{"id":"other-native","cwd":f.project}})
    )
    .into_bytes();
    bytes.extend([0xff, 0xff, b'\n']);
    fs::write(&f.source, bytes).unwrap();
    assert_failure(f.cli().output().unwrap(), "RAG source identity mismatch");
    let f = Fixture::new("codex");
    fs::remove_file(&f.source).unwrap();
    let denied = f.deny.join("blocked");
    private(&denied, "unreadable synthetic fixture");
    symlink(&denied, &f.source).unwrap();
    assert_failure(f.cli().output().unwrap(), "RAG path not verified");
}
#[test]
fn exact_native_metadata_path_must_match_old_path_argument_before_rollout_open() {
    let f = Fixture::new("codex");
    let db = rusqlite::Connection::open(f.home.join("state_5.sqlite")).unwrap();
    db.execute(
        "UPDATE threads SET rollout_path=?1 WHERE id=?2",
        rusqlite::params![f.home.join("sessions/other").to_str().unwrap(), NATIVE],
    )
    .unwrap();
    fs::write(&f.source, b"not a transcript").unwrap();
    // Bounded compatibility for an old explicit rollout path: it cannot select
    // a different file from the protected native metadata.
    let result = f.cli_for(&f.profile, "codex", f.source.to_str().unwrap()).output().unwrap();
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("RAG source identity mismatch") || stderr.contains("RAG scope denied") ||
        stderr.contains("RAG path not verified"), "{stderr}");
}
#[path = "support/rag_qwen_activation.rs"]
mod activation;

fn request(stream: &mut TcpStream) -> (String, Value) {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let first = line.trim_end().to_owned();
    let mut length = 0;
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            if key.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    (
        first,
        if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        },
    )
}
fn respond(stream: &mut TcpStream, status: &str, body: Value) {
    let body = body.to_string();
    write!(stream,"HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{body}",body.len()).unwrap();
}
fn filter_keys(body: &Value) -> Vec<&str> {
    body["filter"]["must"]
        .as_array()
        .unwrap()
        .iter()
        .map(|condition| condition["key"].as_str().unwrap())
        .collect()
}
#[derive(Clone, Copy)]
enum ReplyCase {
    Completed,
    Unknown,
    MissingAckStatus,
    Accepted202,
    Partial206,
    MissingCountStatus,
    PartialCount,
    WrongCount,
    WrongModel,
    MissingIndex,
    MissingModel,
    ChangedSource,
}
fn run(harness: &str, case: ReplyCase) {
    let f = Fixture::new(harness);
    let legacy = fs::read(&f.state).unwrap();
    let versioned = f.home.join("legacy.json.qwen1024-v1");
    let versioned_before = fs::read(&versioned).unwrap();
    let qdrant = TcpListener::bind("127.0.0.1:0").unwrap();
    let embeddings = TcpListener::bind("127.0.0.1:0").unwrap();
    let qurl = format!("http://{}", qdrant.local_addr().unwrap());
    let eurl = format!("http://{}/v1/embeddings", embeddings.local_addr().unwrap());
    let invalid = matches!(
        case,
        ReplyCase::WrongModel
            | ReplyCase::MissingIndex
            | ReplyCase::MissingModel
            | ReplyCase::ChangedSource
    );
    let native_message_id = if harness == "codex" { "line-0" } else { "m" };
    let qthread = thread::spawn(move || {
        let mut stream = qdrant.accept().unwrap().0;
        let (line, _) = request(&mut stream);
        assert_eq!(line, format!("GET /collections/{COLLECTION} HTTP/1.1"));
        respond(&mut stream, "200 OK", json!({"status":"ok","result":{"config":{"params":{"vectors":{"size":DIMENSIONS,"distance":"Cosine"}}}}}));
        drop(stream);
        let mut stream = qdrant.accept().unwrap().0;
        let (line, body) = request(&mut stream);
        assert_eq!(line, format!("POST /collections/{COLLECTION}/points/count HTTP/1.1"));
        assert_eq!(body["exact"], true);
        respond(&mut stream, "200 OK", json!({"status":"ok","result":{"count":0}}));
        drop(stream);
        let mut stream = qdrant.accept().unwrap().0;
        let (line, body) = request(&mut stream);
        assert_eq!(line,format!("POST /collections/{COLLECTION}/points?consistency=all HTTP/1.1"));
        assert_eq!(body["ids"].as_array().unwrap().len(),1);
        assert_eq!(body["with_payload"],true);
        respond(&mut stream,"200 OK",json!({"status":"ok","result":[]}));
        drop(stream);
        if invalid {
            return qdrant;
        }
        let mut stream = qdrant.accept().unwrap().0;
        let (line, body) = request(&mut stream);
        assert_eq!(
            line,
            format!("POST /collections/{COLLECTION}/points/count HTTP/1.1")
        );
        assert_eq!(body["exact"], true);
        respond(
            &mut stream,
            "200 OK",
            json!({"status":"ok","result":{"count":0}}),
        );
        drop(stream);
        let mut stream = qdrant.accept().unwrap().0;
        let (line, body) = request(&mut stream);
        assert_eq!(
            line,
            format!("PUT /collections/{COLLECTION}/points?wait=true HTTP/1.1")
        );
        let points = body["points"].as_array().unwrap();
        assert_eq!(points.len(), 1);
        assert_eq!(points[0]["vector"].as_array().unwrap().len(), DIMENSIONS);
        assert_eq!(points[0]["payload"]["session_id"], NATIVE);
        assert_eq!(points[0]["payload"]["message_id"], native_message_id);
        assert_eq!(points[0]["payload"]["text"], TEXT);
        assert_eq!(points[0]["payload"]["embedding_model"], MODEL);
        for key in ["owner_scope", "source_scope", "source_fingerprint"] {
            assert_eq!(points[0]["payload"][key].as_str().unwrap().len(), 64);
        }
        respond(
            &mut stream,
            match case {
                ReplyCase::Accepted202 => "202 Accepted",
                ReplyCase::Partial206 => "206 Partial Content",
                _ => "200 OK",
            },
            if matches!(case, ReplyCase::MissingAckStatus) {
                json!({"result":{"status":"completed"}})
            } else {
                json!({"status":"ok","result":{"status":if matches!(case,ReplyCase::Unknown){"acknowledged"}else{"completed"}}})
            },
        );
        drop(stream);
        if matches!(
            case,
            ReplyCase::Completed
                | ReplyCase::WrongCount
                | ReplyCase::MissingCountStatus
                | ReplyCase::PartialCount
        ) {
            // One count after the write, by the owning source and its fingerprint.
            let mut stream = qdrant.accept().unwrap().0;
            let (line, body) = request(&mut stream);
            assert_eq!(
                line,
                format!("POST /collections/{COLLECTION}/points/count HTTP/1.1")
            );
            assert_eq!(body["exact"], true);
            assert_eq!(
                filter_keys(&body),
                ["harness", "session_id", "source_scope", "source_fingerprint", "owner_scope", "embedding_model", "embedding_dimensions"]
            );
            respond(
                &mut stream,
                if matches!(case, ReplyCase::PartialCount) {
                    "206 Partial Content"
                } else {
                    "200 OK"
                },
                if matches!(case, ReplyCase::MissingCountStatus) {
                    json!({"result":{"count":1}})
                } else {
                    json!({"status":"ok","result":{"count":if matches!(case,ReplyCase::WrongCount){0}else{1}}})
                },
            );
            drop(stream);
            if matches!(case,ReplyCase::Completed) {
                let mut stream=qdrant.accept().unwrap().0;
                let (line,request_body)=request(&mut stream);
                assert_eq!(line,format!("POST /collections/{COLLECTION}/points?consistency=all HTTP/1.1"));
                assert_eq!(request_body["ids"][0],points[0]["id"]);
                respond(&mut stream,"200 OK",json!({"status":"ok","result":[{"id":points[0]["id"],"payload":points[0]["payload"]}]}));
                drop(stream);
                let mut stream=qdrant.accept().unwrap().0;
                let (line,request_body)=request(&mut stream);
                assert_eq!(line,format!("POST /collections/{COLLECTION}/points/count HTTP/1.1"));
                assert_eq!(request_body["exact"],true);
                respond(&mut stream,"200 OK",json!({"status":"ok","result":{"count":1}}));
            }
        }
        qdrant
    });
    let source_for_embed = f.source.clone();
    let embed_thread = thread::spawn(move || {
        let mut stream = embeddings.accept().unwrap().0;
        let (line, body) = request(&mut stream);
        assert_eq!(line, "POST /v1/embeddings HTTP/1.1");
        assert_eq!(
            body,
            json!({"model":MODEL,"dimensions":DIMENSIONS,"input":[TEXT]})
        );
        let mut reply =
            json!({"model":MODEL,"data":[{"index":0,"embedding":vec![0.25f32;DIMENSIONS]}]});
        if matches!(case, ReplyCase::WrongModel) {
            reply["model"] = json!("wrong-model");
        }
        if matches!(case, ReplyCase::MissingIndex) {
            reply["data"][0].as_object_mut().unwrap().remove("index");
        }
        if matches!(case, ReplyCase::MissingModel) {
            reply.as_object_mut().unwrap().remove("model");
        }
        if matches!(case, ReplyCase::ChangedSource) {
            let mut file = OpenOptions::new()
                .append(true)
                .open(source_for_embed)
                .unwrap();
            file.write_all(b"\n").unwrap();
        }
        respond(&mut stream, "200 OK", reply);
    });
    let output = f
        .cli()
        .env("AGENT_HERDER_QDRANT_URL", &qurl)
        .env("AGENT_HERDER_EMBEDDING_URL", &eurl)
        .output()
        .unwrap();
    match case {
        ReplyCase::Completed => {
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                child_json(&output),
                json!({"harness":harness,"session_id":NATIVE,"indexed":1})
            );
        }
        ReplyCase::Unknown
        | ReplyCase::MissingAckStatus
        | ReplyCase::Accepted202
        | ReplyCase::Partial206 => assert_failure(output, "upsert outcome unknown"),
        ReplyCase::WrongCount | ReplyCase::MissingCountStatus | ReplyCase::PartialCount => {
            assert_failure(output, "reconciliation required")
        }
        ReplyCase::ChangedSource => assert_failure(output, "RAG source changed during read"),
        _ => assert_failure(output, "embeddings unavailable"),
    }
    let qdrant = qthread.join().unwrap();
    embed_thread.join().unwrap();
    qdrant.set_nonblocking(true).unwrap();
    assert!(matches!(qdrant.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
    assert_eq!(fs::read(&f.state).unwrap(), legacy);
    assert_eq!(fs::read(&versioned).unwrap(), versioned_before);
    if matches!(case,ReplyCase::Completed) {
        // Re-run with the fake listeners no longer serving: unchanged
        // checkpoint must succeed without reaching either network endpoint.
        let output=f.cli().env("AGENT_HERDER_QDRANT_URL",&qurl)
            .env("AGENT_HERDER_EMBEDDING_URL",&eurl).output().unwrap();
        assert!(output.status.success(),"{}",String::from_utf8_lossy(&output.stderr));
        assert_eq!(child_json(&output),
            json!({"harness":harness,"session_id":NATIVE,"indexed":0}));
        assert!(matches!(qdrant.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
    }
}
#[test]
fn registered_rollout_writes_only_new_collection() {
    run("codex", ReplyCase::Completed);
}
#[test]
fn registered_sqlite_uses_only_bound_database_snapshot() {
    run("opencode", ReplyCase::Completed);
}
#[test]
fn unknown_upsert_is_not_replayed() {
    run("codex", ReplyCase::Unknown);
}
#[test]
fn wrong_model_and_missing_index_never_mutate() {
    run("codex", ReplyCase::WrongModel);
    run("codex", ReplyCase::MissingIndex);
    run("codex", ReplyCase::MissingModel);
}
#[test]
fn incomplete_count_after_acknowledgment_is_not_replayed() {
    run("codex", ReplyCase::WrongCount);
}
#[test]
fn rollout_changed_after_embedding_never_mutates() {
    run("codex", ReplyCase::ChangedSource);
}
#[test]
fn ambiguous_http_acknowledgment_and_count_never_replay() {
    for case in [
        ReplyCase::MissingAckStatus,
        ReplyCase::Accepted202,
        ReplyCase::Partial206,
        ReplyCase::MissingCountStatus,
        ReplyCase::PartialCount,
    ] {
        run("codex", case);
    }
}

#[test]
fn growing_rollout_indexes_new_message_and_recovers_lost_ack_without_duplicate_write() {
    exercise_incremental(None);
}
#[test]
fn legacy_pending_zero_effect_recovers_exact_missing_points() {
    exercise_incremental(Some((0,false)));
}
#[test]
fn legacy_pending_partial_effect_recovers_only_missing_points() {
    exercise_incremental(Some((1,false)));
}
#[test]
fn legacy_completed_partial_effect_cannot_be_adopted() {
    exercise_incremental(Some((1,true)));
}
fn exercise_incremental(legacy_mode:Option<(usize,bool)>) {
    use std::{collections::BTreeMap, sync::{Arc, Mutex, atomic::{AtomicBool,AtomicUsize,Ordering}},thread::JoinHandle};
    let f=Fixture::new("codex");
    let qdrant=TcpListener::bind("127.0.0.1:0").unwrap();
    let embeddings=TcpListener::bind("127.0.0.1:0").unwrap();
    qdrant.set_nonblocking(true).unwrap();
    embeddings.set_nonblocking(true).unwrap();
    let qurl=format!("http://{}",qdrant.local_addr().unwrap());
    let eurl=format!("http://{}/v1/embeddings",embeddings.local_addr().unwrap());
    let done=Arc::new(AtomicBool::new(false));
    struct Stop(Arc<AtomicBool>);
    impl Drop for Stop {fn drop(&mut self){self.0.store(true,Ordering::SeqCst);}}
    let _stop=Stop(done.clone());
    let store=Arc::new(Mutex::new(BTreeMap::<String,Value>::new()));
    let writes=Arc::new(AtomicUsize::new(0));
    let embedded=Arc::new(AtomicUsize::new(0));
    let lose=Arc::new(AtomicBool::new(false));
    let drop_before_effect=Arc::new(AtomicBool::new(false));
    let partial_effect_limit=Arc::new(AtomicUsize::new(usize::MAX));
    let qthread:JoinHandle<()> = {
        let (done,store,writes,lose,drop_before_effect,partial_effect_limit)=(done.clone(),store.clone(),writes.clone(),lose.clone(),drop_before_effect.clone(),partial_effect_limit.clone());
        thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                let mut stream=match qdrant.accept(){
                    Ok((s,_))=>s,
                    Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{thread::sleep(Duration::from_millis(5));continue;}
                    Err(e)=>panic!("{e}"),
                };
                let (line,body)=request(&mut stream);
                if line==format!("GET /collections/{COLLECTION} HTTP/1.1") {
                    respond(&mut stream,"200 OK",json!({"status":"ok","result":{"config":{"params":{"vectors":{"size":DIMENSIONS,"distance":"Cosine"}}}}}));
                } else if line==format!("POST /collections/{COLLECTION}/points/count HTTP/1.1") {
                    let must=body["filter"]["must"].as_array().unwrap();
                    assert!(must.iter().any(|v|v["key"]=="owner_scope"));
                    let count=store.lock().unwrap().values().filter(|r|must.iter().all(|m|r["payload"][m["key"].as_str().unwrap()]==m["match"]["value"])).count();
                    respond(&mut stream,"200 OK",json!({"status":"ok","result":{"count":count}}));
                } else if line==format!("POST /collections/{COLLECTION}/points?consistency=all HTTP/1.1") {
                    let data=store.lock().unwrap();
                    let found:Vec<_>=body["ids"].as_array().unwrap().iter().filter_map(|id|data.get(id.as_str().unwrap()).map(|r|json!({"id":r["id"],"payload":r["payload"]}))).collect();
                    respond(&mut stream,"200 OK",json!({"status":"ok","result":found}));
                } else if line==format!("PUT /collections/{COLLECTION}/points?wait=true HTTP/1.1") {
                    if drop_before_effect.swap(false,Ordering::SeqCst) {continue;}
                    let mut data=store.lock().unwrap();
                    let limit=partial_effect_limit.swap(usize::MAX,Ordering::SeqCst);
                    for row in body["points"].as_array().unwrap().iter().take(limit) {
                        assert!(data.insert(row["id"].as_str().unwrap().into(),row.clone()).is_none(),"duplicate write");
                        writes.fetch_add(1,Ordering::SeqCst);
                    }
                    if !lose.swap(false,Ordering::SeqCst) {
                        respond(&mut stream,"200 OK",json!({"status":"ok","result":{"status":"completed"}}));
                    }
                    // Dropping response after accept simulates provider-side
                    // effect with a lost ACK, not an injected fake success.
                } else {panic!("unexpected {line}");}
            }
        })
    };
    let ethread= {
        let (done,embedded)=(done.clone(),embedded.clone());
        thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                let mut stream=match embeddings.accept(){
                    Ok((s,_))=>s,
                    Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{thread::sleep(Duration::from_millis(5));continue;}
                    Err(e)=>panic!("{e}"),
                };
                let (line,body)=request(&mut stream);
                assert_eq!(line,"POST /v1/embeddings HTTP/1.1");
                assert_eq!(body["model"],MODEL);
                assert_eq!(body["dimensions"],DIMENSIONS);
                let inputs=body["input"].as_array().unwrap();
                embedded.fetch_add(inputs.len(),Ordering::SeqCst);
                let data:Vec<_>=inputs.iter().enumerate().map(|(i,_)|json!({"index":i,"embedding":vec![0.25f32;DIMENSIONS]})).collect();
                respond(&mut stream,"200 OK",json!({"model":MODEL,"data":data}));
            }
        })
    };
    let run=||f.cli().env("AGENT_HERDER_QDRANT_URL",&qurl).env("AGENT_HERDER_EMBEDDING_URL",&eurl).output().unwrap();
    let indexed=|out:Output| {
        assert!(out.status.success(),"{}",String::from_utf8_lossy(&out.stderr));
        child_json(&out)["indexed"].as_u64().unwrap()
    };
    let append=|text:&str,ts:&str| {
        let mut file=OpenOptions::new().append(true).open(&f.source).unwrap();
        writeln!(file,"{}",json!({"type":"response_item","timestamp":ts,"payload":{"type":"message","role":"assistant","content":[{"text":text}]}})).unwrap();
    };
    if let Some((persisted,complete_marker))=legacy_mode {
        append("A second synthetic message for a legacy marker.","2026-01-01T00:01:00Z");
        partial_effect_limit.store(persisted,Ordering::SeqCst);
        lose.store(true,Ordering::SeqCst);
        assert_failure(run(),"upsert outcome unknown");
        assert_eq!(writes.load(Ordering::SeqCst),persisted);
        // Replace only our synthetic V2 pending fixture with the old format.
        // Old and new initial-round fingerprint algorithms are the same:
        // identical full point payload (before source_fingerprint), model/dim.
        let dir=f.profile.parent().unwrap().join("rag-qwen1024-v1.receipts");
        let checkpoint=fs::read_dir(&dir).unwrap().map(|e|e.unwrap().path())
            .find(|p|p.file_name().unwrap().to_string_lossy().ends_with(".v2.json")).unwrap();
        let state:Value=serde_json::from_slice(&fs::read(&checkpoint).unwrap()).unwrap();
        assert_eq!(state["pending"]["entries"].as_array().unwrap().len(),2);
        let fingerprint=state["pending"]["fingerprint"].as_str().unwrap();
        let key=checkpoint.file_name().unwrap().to_str().unwrap().strip_suffix(".v2.json").unwrap();
        let mut marker=format!("{}\n",json!({"state":"pending","source_fingerprint":fingerprint,"points":2}));
        if complete_marker {marker.push_str(&format!("{}\n",json!({"state":"completed","points":2})));}
        let legacy=dir.join(format!("{key}.jsonl"));
        private(&legacy,&marker);
        fs::remove_file(&checkpoint).unwrap();
        let existing=store.lock().unwrap().clone();
        if complete_marker {
            assert_failure(run(),"reconciliation required");
            assert_eq!(writes.load(Ordering::SeqCst),persisted);
            assert_eq!(embedded.load(Ordering::SeqCst),2);
            assert!(!checkpoint.exists(),"completed inconsistent claim was adopted");
        } else {
            assert_eq!(indexed(run()),(2-persisted) as u64);
            assert_eq!(indexed(run()),0);
            assert_eq!(writes.load(Ordering::SeqCst),2);
            assert_eq!(embedded.load(Ordering::SeqCst),4-persisted);
            let actual=store.lock().unwrap();
            assert_eq!(actual.len(),2);
            for (id,row) in existing {assert_eq!(actual.get(&id),Some(&row));}
            assert!(checkpoint.exists());
        }
        assert_eq!(fs::read_to_string(&legacy).unwrap(),marker);
        done.store(true,Ordering::SeqCst);
        qthread.join().unwrap();
        ethread.join().unwrap();
        return;
    }
    assert_eq!(indexed(run()),1);
    let initial=store.lock().unwrap().clone();
    assert_eq!(indexed(run()),0);
    assert_eq!(writes.load(Ordering::SeqCst),1);
    assert_eq!(embedded.load(Ordering::SeqCst),1);
    const GROWTH:&str="A newly appended synthetic message uniquely searchable.";
    append(GROWTH,"2026-01-01T00:01:00Z");
    assert_eq!(indexed(run()),1);
    {
        let data=store.lock().unwrap();
        assert_eq!(data.len(),2);
        for (id,row) in &initial {assert_eq!(data.get(id),Some(row));}
        assert!(data.values().any(|r|r["payload"]["text"]==GROWTH));
    }
    const LOST:&str="A third synthetic message written before a lost response.";
    append(LOST,"2026-01-01T00:02:00Z");
    lose.store(true,Ordering::SeqCst);
    assert_failure(run(),"upsert outcome unknown");
    assert_eq!(writes.load(Ordering::SeqCst),3);
    assert_eq!(indexed(run()),0); // recipient readback resolves pending
    assert_eq!(indexed(run()),0);
    assert_eq!(writes.load(Ordering::SeqCst),3);
    assert_eq!(embedded.load(Ordering::SeqCst),3);
    assert!(store.lock().unwrap().values().any(|r|r["payload"]["text"]==LOST));
    const MISSING:&str="A fourth synthetic message whose first PUT never took effect.";
    append(MISSING,"2026-01-01T00:03:00Z");
    drop_before_effect.store(true,Ordering::SeqCst);
    assert_failure(run(),"upsert outcome unknown");
    assert_eq!(writes.load(Ordering::SeqCst),3);
    assert_eq!(indexed(run()),1); // exact missing ID + count, not blind whole-session retry
    assert_eq!(indexed(run()),0);
    assert_eq!(writes.load(Ordering::SeqCst),4);
    assert_eq!(embedded.load(Ordering::SeqCst),5);
    assert!(store.lock().unwrap().values().any(|r|r["payload"]["text"]==MISSING));
    done.store(true,Ordering::SeqCst);
    qthread.join().unwrap();
    ethread.join().unwrap();
}
