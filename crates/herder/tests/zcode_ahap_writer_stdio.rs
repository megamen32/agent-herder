//! Stdio smoke for the combined ZCode AHAP binary: the Writer methods are advertised
//! with synthetic queue delivery, and a write is denied while the lease journal is not
//! Rust-owned. No native server runs here, so no native call can succeed.
use herder::adapters::external_registry::Backend;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use futures_util::StreamExt;

fn call(
    stdin: &mut impl Write,
    lines: &mut impl Iterator<Item = std::io::Result<String>>,
    request: Value,
) -> Value {
    writeln!(stdin, "{request}").unwrap();
    stdin.flush().unwrap();
    let line = lines.next().expect("reply line").expect("utf-8 reply");
    serde_json::from_str(&line).expect("json reply")
}

#[test]
fn writer_methods_are_advertised_and_denied_without_a_rust_lease() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let cwd = dir.path().join("work");
    let state = dir.path().join("leases");
    for path in [&home, &cwd, &state] {
        std::fs::create_dir(path).unwrap();
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_zcode_ahap"))
        .env_clear()
        .env("AHAP_VERSION", "0.1")
        .env("AHAP_HARNESS", "zcode")
        .env("AHAP_ZCODE_TRANSPORT", "official-server")
        .env("HOME", &home)
        .env("AHAP_ZCODE_CWD", &cwd)
        .env("AHAP_ZCODE_STATE_DIR", &state)
        .env("AHAP_ZCODE_LEASE_GENERATION", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();

    let init = call(
        &mut stdin,
        &mut lines,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"harness":"zcode","ahapVersion":"0.1"}}),
    );
    let caps = &init["result"]["capabilities"];
    assert_eq!(caps["deliveryModes"], json!(["queue", "steer"]));
    let methods = caps["methods"].as_array().unwrap();
    for method in [
        "sendMessage",
        "cancelTurn",
        "getMessageAdmission",
        "createSession",
        "listSessions",
    ] {
        assert!(methods.contains(&json!(method)), "{method}");
    }

    let ready = call(
        &mut stdin,
        &mut lines,
        json!({"jsonrpc":"2.0","id":2,"method":"init","params":{}}),
    );
    assert!(ready.get("error").is_none(), "{ready}");

    let denied = call(
        &mut stdin,
        &mut lines,
        json!({"jsonrpc":"2.0","id":3,"method":"sendMessage","params":{"id":"s1","options":{"inputId":"i1","message":"hi","queue":true}}}),
    );
    assert_eq!(denied["error"]["code"], -32000, "{denied}");

    let bye = call(
        &mut stdin,
        &mut lines,
        json!({"jsonrpc":"2.0","id":4,"method":"shutdown","params":{}}),
    );
    assert!(bye.get("error").is_none(), "{bye}");
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

const HELD: &str = "held-session";
const FREE: &str = "free-session";

/// Fake ZCode official server on loopback: answers the capability POST and accepts the
/// host WebSocket. Every TCP connection is counted.
struct FakeZcode {
    connections: Arc<AtomicUsize>,
}

fn spawn_fake(server_root: &Path) -> FakeZcode {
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
    let fake = FakeZcode {
        connections: Arc::default(),
    };
    let connections = fake.connections.clone();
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
                connections.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(serve_one(stream));
            }
        });
    });
    fake
}

async fn serve_one(stream: tokio::net::TcpStream) {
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
        let mut sink = vec![0; headers.len()];
        let mut stream = stream;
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
    while let Some(Ok(_)) = socket.next().await {}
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

/// A Rust-owned journal at generation 1, so the Writer reaches its hold check.
fn rust_owned_lease(state: &Path) {
    let store = herder::application::adapter_lease::Store::new(state, "local", "zcode-official").unwrap();
    let journal = store.load().unwrap();
    let stopped = store
        .lifecycle(&journal, || Ok(herder::application::adapter_lease::Step::FreshReader))
        .unwrap();
    store.start(&stopped, Backend::Rust, |_| Ok(())).unwrap();
}

fn send_sync_message(session: &str) -> Value {
    json!({"jsonrpc":"2.0","id":3,"method":"sendMessage","params":{"id":session,"options":{"inputId":"i1","message":"hi","queue":false}}})
}

struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    cwd: PathBuf,
    state: PathBuf,
    stops: PathBuf,
}

fn fixture() -> Fixture {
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
        std::fs::create_dir(path).unwrap();
    }
    store_with_held_session(&fixture.stops);
    rust_owned_lease(&fixture.state);
    fixture
}

fn spawn_writer(fixture: &Fixture) -> std::process::Child {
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

/// Runs one synchronous send against the built binary and returns its reply.
fn sync_send(session: &str, fixture: &Fixture) -> Value {
    let mut child = spawn_writer(fixture);
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let _ = call(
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
    let reply = call(&mut stdin, &mut lines, send_sync_message(session));
    drop(stdin);
    let _ = child.wait();
    reply
}

#[test]
fn a_held_session_is_refused_before_any_native_call() {
    let fixture = fixture();
    let fake = spawn_fake(&fixture.home.join(".zcode/server"));
    let reply = sync_send(HELD, &fixture);
    assert_eq!(reply["error"]["code"], -32000, "{reply}");
    assert!(reply["error"]["data"]["reason"].is_string(), "{reply}");
    assert_eq!(fake.connections.load(Ordering::SeqCst), 0);
}

#[test]
fn a_free_session_reaches_the_native_server() {
    let fixture = fixture();
    let fake = spawn_fake(&fixture.home.join(".zcode/server"));
    let _ = sync_send(FREE, &fixture);
    // Capability POST plus the authenticated WebSocket upgrade: the native transport was
    // opened. The fake never sends the host hello, so the send itself ends unanswered.
    assert!(fake.connections.load(Ordering::SeqCst) >= 2);
}
