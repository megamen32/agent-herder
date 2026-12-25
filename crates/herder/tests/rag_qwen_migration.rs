//! Loopback-only smoke of the actual CLI; no native or live transcript data.
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Output},
    thread,
    time::Duration,
};

const COLLECTION: &str = "agent_herder_sessions_v1_qwen1024_v1";
const MODEL: &str = "qwen3-embedding-fast-1024-v1";
const DIMENSIONS: usize = 1024;
const PROJECT: &str = "/synthetic/approved-project";
const SESSION: &str = "synthetic-qwen-session";
const TEXT: &str = "Synthetic fixture message, no real transcript content.";

fn request(stream: &mut TcpStream) -> (String, Value) {
    // Timeout is only a failure bound; the socket and HTTP framing synchronize the fixture.
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let first_line = line.trim_end().to_owned();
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
        first_line,
        if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        },
    )
}

fn respond(stream: &mut TcpStream, status: &str, body: Value) {
    let body = body.to_string();
    write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{body}", body.len()).unwrap();
}

fn legacy_state(enabled: bool) -> Value {
    json!({"options":{"enabled":enabled,"harnesses":{"codex":true}},
        "checkpoints":{"legacy-only":123},"run":{"status":"done","indexed":456}})
}

fn write_scope(path: &Path, source: &Path) {
    fs::write(
        path,
        format!(
            "deny\t/synthetic/restricted-project\nallow\tcodex\t{}\t{PROJECT}\n",
            source.display()
        ),
    )
    .unwrap();
}

fn cli(home: &Path, source: &Path, state: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_herder_rag_index"));
    command
        .env_clear()
        .env("HOME", home)
        .env("AGENT_HERDER_RAG_STATE", state)
        .env("AGENT_HERDER_INDEXING_SETTINGS", home.join("indexing.json"))
        .env("AGENT_HERDER_EMBEDDING_TOKEN", "synthetic-embedding-token")
        .env("AGENT_HERDER_QDRANT_URL", "http://127.0.0.1:1")
        .env("AGENT_HERDER_EMBEDDING_URL", "http://127.0.0.1:1")
        .args(["codex", source.to_str().unwrap()]);
    command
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
fn scope_and_opt_in_deny_before_opening_missing_fixture() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let source = home.join("deliberately-absent.jsonl");
    let state = home.join("legacy.json");
    let scope = home.join("scope.tsv");
    fs::write(&state, legacy_state(false).to_string()).unwrap();
    assert_failure(
        cli(home, &source, &state).output().unwrap(),
        "RAG scope required",
    );
    write_scope(&scope, &home.join("different-session.jsonl"));
    assert_failure(
        cli(home, &source, &state)
            .env("AGENT_HERDER_RAG_SCOPE_FILE", &scope)
            .output()
            .unwrap(),
        "RAG scope denied",
    );
    write_scope(&scope, &source);
    assert_failure(
        cli(home, &source, &state)
            .env("AGENT_HERDER_RAG_SCOPE_FILE", &scope)
            .output()
            .unwrap(),
        "indexing paused",
    );
    assert!(!source.exists());
}

#[test]
fn synthetic_cli_writes_only_new_1024_collection_and_preserves_legacy_state() {
    assert_eq!(herder::rag::COLLECTION, COLLECTION);
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let source = home.join("fixture.jsonl");
    let state = home.join("legacy.json");
    let scope = home.join("scope.tsv");
    let legacy = legacy_state(true).to_string();
    fs::write(&state, &legacy).unwrap();
    write_scope(&scope, &source);
    fs::write(&source, format!("{}\n{}\n",
        json!({"type":"session_meta","payload":{"id":SESSION,"title":"synthetic","cwd":PROJECT}}),
        json!({"type":"response_item","timestamp":"2026-01-01T00:00:00Z", "payload":{"type":"message","role":"user","content":[{"text":TEXT}]}}))).unwrap();

    let qdrant = TcpListener::bind("127.0.0.1:0").unwrap();
    let embeddings = TcpListener::bind("127.0.0.1:0").unwrap();
    let qurl = format!("http://{}", qdrant.local_addr().unwrap());
    let eurl = format!("http://{}", embeddings.local_addr().unwrap());
    let qdrant_thread = thread::spawn(move || {
        let mut stream = qdrant.accept().unwrap().0;
        let (line, _) = request(&mut stream);
        assert_eq!(line, format!("GET /collections/{COLLECTION} HTTP/1.1"));
        respond(&mut stream, "404 Not Found", json!({}));
        drop(stream);
        let mut stream = qdrant.accept().unwrap().0;
        let (line, body) = request(&mut stream);
        assert_eq!(line, format!("PUT /collections/{COLLECTION} HTTP/1.1"));
        assert_eq!(
            body,
            json!({"vectors":{"size":DIMENSIONS,"distance":"Cosine"}})
        );
        respond(&mut stream, "200 OK", json!({"result":true}));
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
        assert_eq!(points[0]["payload"]["session_id"], SESSION);
        assert_eq!(points[0]["payload"]["text"], TEXT);
        respond(
            &mut stream,
            "200 OK",
            json!({"result":{"status":"completed"}}),
        );
    });
    let embed_thread = thread::spawn(move || {
        let mut stream = embeddings.accept().unwrap().0;
        let (line, body) = request(&mut stream);
        assert_eq!(line, "POST /v1/embeddings HTTP/1.1");
        assert_eq!(
            body,
            json!({"model":MODEL,"dimensions":DIMENSIONS,"input":[TEXT]})
        );
        respond(
            &mut stream,
            "200 OK",
            json!({"data":[{"embedding":vec![0.25f32;DIMENSIONS]}]}),
        );
    });
    let output = cli(home, &source, &state)
        .env("AGENT_HERDER_RAG_SCOPE_FILE", &scope)
        .env("AGENT_HERDER_QDRANT_URL", &qurl)
        .env(
            "AGENT_HERDER_EMBEDDING_URL",
            format!("{eurl}/v1/embeddings"),
        )
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!({"harness":"codex","session_id":SESSION,"indexed":1})
    );
    qdrant_thread.join().unwrap();
    embed_thread.join().unwrap();
    assert_eq!(fs::read_to_string(&state).unwrap(), legacy);
    assert!(!home.join("legacy.json.qwen1024-v1").exists());
}
