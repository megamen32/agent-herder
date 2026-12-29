use super::super::read::{CodexReadError, CodexReader};
use super::*;
use std::os::unix::{
    fs::{DirBuilderExt, PermissionsExt, symlink},
    net::UnixListener,
};
use tokio_tungstenite::tungstenite::{WebSocket, accept};

#[test]
fn rpc_completion_decision_table() {
    let reply = |value| Ok(Ok(value));
    let cases = [
        (
            "matching result",
            reply(json!({"id": 7, "result": {"ok": true}})),
            json!({"result": {"ok": true}}),
        ),
        (
            "null result is present",
            reply(json!({"id": 7, "result": null})),
            json!({"result": null}),
        ),
        (
            "matching response wins over notification",
            reply(json!({"id": 7, "method": "event", "result": 1})),
            json!({"result": 1}),
        ),
        (
            "server user question with overlapping id is not an RPC result",
            reply(json!({"id":7,"method":"item/tool/requestUserInput","params":{"threadId":"t"}})),
            json!({"notification":{"id":7,"method":"item/tool/requestUserInput","params":{"threadId":"t"}}}),
        ),
        (
            "missing result",
            reply(json!({"id": 7})),
            json!({"error": "malformed response for Codex request 7; outcome may be unknown: missing result", "transport_lost": false}),
        ),
        (
            "error wins over result",
            reply(
                json!({"id": 7, "error": {"code": -32600, "message": "rejected"}, "result": "ignored"}),
            ),
            json!({"error": "Codex app-server RPC error for request 7, code Some(-32600): rejected", "transport_lost": false}),
        ),
        (
            "null error remains error",
            reply(json!({"id": 7, "error": null, "result": "ignored"})),
            json!({"error": "Codex app-server RPC error for request 7, code None: unspecified RPC error", "transport_lost": false}),
        ),
        (
            "late ID",
            reply(json!({"id": 6, "result": "late"})),
            json!("discard"),
        ),
        (
            "future ID",
            reply(json!({"id": 8, "result": "other"})),
            json!("discard"),
        ),
        (
            "string ID is not numeric ID",
            reply(json!({"id": "7", "result": "other"})),
            json!("discard"),
        ),
        (
            "unrelated result",
            reply(json!({"result": "other"})),
            json!("discard"),
        ),
        (
            "notification",
            reply(json!({"method": "thread/updated", "params": {"threadId": "t"}})),
            json!({"notification": {"method": "thread/updated", "params": {"threadId": "t"}}}),
        ),
        (
            "unrelated ID with method is notification",
            reply(json!({"id": 8, "method": "event"})),
            json!({"notification": {"id": 8, "method": "event"}}),
        ),
        (
            "nonstring method is discarded",
            reply(json!({"method": 9})),
            json!("discard"),
        ),
        (
            "reader EOF",
            Ok(Err(IncomingError::Disconnected)),
            json!({"error": "Codex app-server disconnected after request 7; outcome may be unknown", "transport_lost": true}),
        ),
        (
            "channel disconnected",
            Err(RecvTimeoutError::Disconnected),
            json!({"error": "Codex app-server disconnected after request 7; outcome may be unknown", "transport_lost": true}),
        ),
        (
            "read failure",
            Ok(Err(IncomingError::Read(io::Error::other("broken reader")))),
            json!({"error": "could not read response for Codex request 7; outcome may be unknown: broken reader", "transport_lost": true}),
        ),
        (
            "malformed response",
            Ok(Err(IncomingError::Malformed("invalid JSON".into()))),
            json!({"error": "malformed response for Codex request 7; outcome may be unknown: invalid JSON", "transport_lost": false}),
        ),
        (
            "deadline expired",
            Err(RecvTimeoutError::Timeout),
            json!({"error": "Codex app-server request 7 timed out; outcome may be unknown", "transport_lost": false}),
        ),
    ];
    for (name, observed, expected) in cases {
        let actual = match classify_rpc_completion(7, observed) {
            RpcDecision::Complete(Ok(value)) => json!({"result": value}),
            RpcDecision::Complete(Err(error)) => {
                json!({"error": error.to_string(), "transport_lost": false})
            }
            RpcDecision::TransportLost(error) => {
                json!({"error": error.to_string(), "transport_lost": true})
            }
            RpcDecision::Notification(value) => json!({"notification": value}),
            RpcDecision::Discard => json!("discard"),
        };
        assert_eq!(actual, expected, "{name}");
    }

    let source = io::Error::new(io::ErrorKind::BrokenPipe, "source retained");
    match classify_rpc_completion(23, Ok(Err(IncomingError::Read(source)))) {
        RpcDecision::TransportLost(RpcError::Read { request_id, source }) => {
            assert_eq!(request_id, 23);
            assert_eq!(source.kind(), io::ErrorKind::BrokenPipe);
            assert_eq!(source.to_string(), "source retained");
        }
        _ => panic!("read source and request ID must be retained"),
    }
}

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("hpx-{}-{unique:x}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn resolves_owned_sockets_and_rejects_invalid_socket_paths() {
    let TestDirectory(root) = &TestDirectory::new();
    let socket = root.join("socket");
    let _listener = UnixListener::bind(&socket).unwrap();
    let alias = root.join("alias");
    symlink("socket", &alias).unwrap();
    let uid = unsafe { libc::geteuid() };
    assert_eq!(resolve_socket(&socket, uid).unwrap(), socket);
    assert_eq!(resolve_socket(&alias, uid).unwrap(), socket);
    assert_eq!(
        resolve_socket(&alias, uid.wrapping_add(1))
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );

    let file = root.join("file");
    fs::write(&file, "").unwrap();
    let file_alias = root.join("file-alias");
    symlink(&file, &file_alias).unwrap();
    let dangling = root.join("dangling");
    symlink("missing", &dangling).unwrap();
    let control_character = root.join("bad\ns");
    let _control_listener = UnixListener::bind(&control_character).unwrap();
    let invalid_target = root.join("invalid-target");
    symlink(&control_character, &invalid_target).unwrap();
    for invalid in [
        PathBuf::new(),
        PathBuf::from("relative.sock"),
        root.clone(),
        root.join("../")
            .join(root.file_name().unwrap())
            .join("socket"),
        control_character,
        invalid_target,
        file,
        file_alias,
        dangling,
    ] {
        assert!(resolve_socket(&invalid, uid).is_err(), "{invalid:?}");
    }

    let writable = root.join("writable");
    fs::create_dir(&writable).unwrap();
    fs::set_permissions(&writable, fs::Permissions::from_mode(0o777)).unwrap();
    let untrusted_alias = writable.join("alias");
    symlink(&socket, &untrusted_alias).unwrap();
    assert_eq!(
        resolve_socket(&untrusted_alias, uid).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
}

fn accept_proxy(listener: &UnixListener) -> WebSocket<UnixStream> {
    let (stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    accept(stream).unwrap()
}

fn rpc(websocket: &mut WebSocket<UnixStream>, method: &str) -> Value {
    let message = websocket.read().unwrap();
    let request: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
    assert_eq!(request["method"], method);
    request["id"].clone()
}

fn reply(websocket: &mut WebSocket<UnixStream>, id: Value, result: Value) {
    websocket
        .send(Message::text(
            json!({"id": id, "result": result}).to_string(),
        ))
        .unwrap();
}

fn write_test_proxy(root: &Path) {
    fs::write(
        root.join("app-server"),
        r#"import os, socket, sys, threading
home = os.environ['CODEX_HOME']
with open(os.path.join(home, 'launches'), 'a') as launches:
    print(' '.join(sys.argv[:3]), file=launches)
assert sys.argv == ['app-server', 'proxy', '--sock', os.path.join(home, 'socket')]
assert os.environ['HOME'] == os.getcwd() == home
assert set(os.environ) <= {'CODEX_HOME', 'HOME', 'PATH', 'LC_CTYPE', 'OPENCODEX_API_AUTH_TOKEN'}
with socket.socket(socket.AF_UNIX) as peer:
    peer.connect(sys.argv[3])
    def upstream():
        while (data := os.read(0, 65536)):
            peer.sendall(data)
        peer.shutdown(socket.SHUT_WR)
    threading.Thread(target=upstream, daemon=True).start()
    while (data := peer.recv(65536)):
        sys.stdout.buffer.write(data)
        sys.stdout.buffer.flush()
"#,
    )
    .unwrap();
}

#[test]
fn admitted_receipt_deadline_includes_replacement_proxy_handshake() {
    use crate::domain::{
        adapter::NativeReceipt,
        address::{InstanceRef, NodeRef, SessionAddress},
    };
    let TestDirectory(root) = &TestDirectory::new();
    let socket = root.join("socket");
    let listener = UnixListener::bind(&socket).unwrap();
    write_test_proxy(root);
    let home = root.clone();
    let server = thread::spawn(move || {
        let mut websocket = accept_proxy(&listener);
        let id = rpc(&mut websocket, "initialize");
        reply(&mut websocket, id, json!({"codexHome": home}));
        rpc(&mut websocket, "initialized");
        let id = rpc(&mut websocket, "thread/read");
        websocket
            .send(Message::text(
                json!({"id":id, "error":{
                    "code": -32600, "message":"invalid paginated history lineage"
                }})
                .to_string(),
            ))
            .unwrap();
        let (_replacement, _) = listener.accept().unwrap();
        thread::sleep(Duration::from_secs(2));
    });
    let receipt = NativeReceipt {
        native_id: "receipt".into(),
        target: SessionAddress {
            native_session_id: "thread".into(),
            instance: InstanceRef {
                node: NodeRef("node".into()),
                instance_id: "fixture".into(),
            },
        },
    };
    let mut reader = CodexReader::open(
        CodexInstance {
            instance_id: "fixture".into(),
            executable: PathBuf::from("/usr/bin/python3"),
            code_home: root.clone(),
            cwd: root.clone(),
            socket_path: Some(socket),
        },
        Duration::from_millis(500),
    )
    .unwrap();
    let start = Instant::now();
    let result = reader.observe_admitted_recovery(&receipt, "key");
    let elapsed = start.elapsed();
    server.join().unwrap();
    assert!(result.is_err());
    assert!(
        elapsed < Duration::from_millis(1500),
        "reconnect exceeded the receipt deadline: {elapsed:?}"
    );
}

#[test]
fn registered_batch_reads_only_loaded_threads() {
    let TestDirectory(root) = &TestDirectory::new();
    let socket = root.join("socket");
    let listener = UnixListener::bind(&socket).unwrap();
    write_test_proxy(root);
    let db = rusqlite::Connection::open(root.join("state_5.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY, cwd, title, model, updated_at, rollout_path, archived, source);
        WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<298)
        INSERT INTO threads SELECT i,'/work','title','m',7,'/rollout',i=4,NULL FROM n;
        UPDATE threads SET source='{\"subagent\":{\"thread_spawn\":{\"parent_thread_id\":\"3\"}}}' WHERE id='5';").unwrap();
    let home = root.clone();
    let server = thread::spawn(move || {
        let mut ws = accept_proxy(&listener);
        let id = rpc(&mut ws, "initialize");
        reply(&mut ws, id, json!({"codexHome":home}));
        rpc(&mut ws, "initialized");
        // Same fake app-server socket, same 300 IDs, pre-optimization loop.
        for thread in 0..300 {
            let id = rpc(&mut ws, "thread/read");
            reply(&mut ws, id, json!({"thread":{"id":thread.to_string(),"status":"notLoaded"}}));
        }
        for _ in 0..2 {
            let id = rpc(&mut ws, "thread/loaded/list");
            reply(&mut ws, id, json!({"data":["0","1","2"]}));
            for thread in ["0", "1", "2", "299"] {
                let id = rpc(&mut ws, "thread/read");
                let status = match thread {
                    "0" => json!({"type":"active","activeFlags":["waitingOnApproval"]}),
                    "299" => json!("notLoaded"),
                    _ => json!("idle"),
                };
                reply(
                    &mut ws,
                    id,
                    json!({"thread":{"id":thread,"cwd":"/work","name":"title","model":"m","updatedAt":7,"path":"/rollout","status":status}}),
                );
            }
        }
        // A missing loaded snapshot, a locked index, and a changed schema
        // all retain the legacy bounded thread/read path.
        for data in [json!(null), json!([]), json!([])] {
            let id = rpc(&mut ws, "thread/loaded/list");
            reply(&mut ws, id, json!({"data":data}));
            let id = rpc(&mut ws, "thread/read");
            reply(&mut ws, id, json!({"thread":{"id":"3","status":"active"}}));
        }
    });
    let mut reader = CodexReader::open(
        CodexInstance {
            instance_id: "fixture".into(),
            executable: PathBuf::from("/usr/bin/python3"),
            code_home: root.clone(),
            cwd: root.clone(),
            socket_path: Some(socket),
        },
        Duration::from_secs(2),
    )
    .unwrap();
    let ids: Vec<_> = (0..300).map(|i| i.to_string()).collect();
    let before = Instant::now();
    let deadline = before + Duration::from_secs(30);
    let count = ids.iter().filter(|id| reader.registered_thread_metadata(id, deadline).is_some()).count();
    eprintln!("synthetic metadata legacy loop: {count} rows, 300 reads, elapsed {:?}", before.elapsed());
    assert_eq!(count, 300);
    for pass in 0..2 {
        if pass == 1 {
            db.execute_batch("ALTER TABLE threads ADD COLUMN updated_at_ms INTEGER;
                UPDATE threads SET title='renamed', updated_at_ms=1700000000123, archived=1 WHERE id='6';
                UPDATE threads SET updated_at=1700000000456 WHERE id='7';").unwrap();
        }
        let started = Instant::now();
        let rows = reader.registered_batch(
            ids.iter().map(String::as_str),
            Instant::now() + Duration::from_secs(3),
        );
        assert_eq!(rows.len(), 300);
        assert_eq!(rows["0"].0["status"], "needs_input");
        assert_eq!(rows["1"].0["status"], "idle");
        assert_eq!(rows["5"].0["parentThreadId"], "3");
        assert_eq!(rows["6"].0["name"], if pass == 0 {"title"} else {"renamed"});
        assert_eq!(rows["6"].0["updated_at_ms"], if pass == 0 {7000_i64} else {1700000000123_i64});
        assert_eq!(rows["7"].0["updated_at_ms"], if pass == 0 {7000_i64} else {1700000000456_i64});
        let archived = crate::adapters::codex::inventory::archived_states(root, ["6"].into_iter()).unwrap();
        assert_eq!(archived["6"], pass == 1);
        eprintln!("synthetic metadata batch pass {pass}: {} rows, elapsed {:?}", rows.len(), started.elapsed());
        for key in ["3", "4"] {
            let mut expected = rows["299"].clone();
            expected.0["id"] = json!(key);
            expected.0["native_session_id"] = json!(key);
            assert_eq!(rows[key], expected);
        }
    }
    let fallback =
        reader.registered_batch(["3"].into_iter(), Instant::now() + Duration::from_secs(2));
    assert_eq!(fallback["3"].0["status"], "running");
    db.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let locked = reader.registered_batch(["3"].into_iter(), Instant::now() + Duration::from_secs(3));
    db.execute_batch("ROLLBACK").unwrap();
    assert_eq!(locked["3"].0["runtime_status"], "running");
    db.execute_batch("DROP TABLE threads; CREATE TABLE threads(id TEXT PRIMARY KEY);").unwrap();
    let changed = reader.registered_batch(["3"].into_iter(), Instant::now() + Duration::from_secs(2));
    assert_eq!(changed["3"].0["runtime_status"], "running");
    server.join().unwrap();
}

#[test]
fn registered_thread_metadata_reads_the_live_runtime_status() {
    let TestDirectory(root) = &TestDirectory::new();
    let socket = root.join("socket");
    let listener = UnixListener::bind(&socket).unwrap();
    write_test_proxy(root);
    let home = root.clone();
    let server = thread::spawn(move || {
        let mut websocket = accept_proxy(&listener);
        let id = rpc(&mut websocket, "initialize");
        reply(&mut websocket, id, json!({"codexHome": home}));
        rpc(&mut websocket, "initialized");
        // The controller reports `status` as an object, never a bare string.
        for (thread, status, flags) in [
            ("running", "active", json!([])),
            ("waiting", "active", json!(["waitingOnApproval"])),
            ("done", "idle", json!([])),
            ("broken", "systemError", json!([])),
            ("unloaded", "notLoaded", Value::Null),
        ] {
            let id = rpc(&mut websocket, "thread/read");
            reply(
                &mut websocket,
                id,
                json!({"thread":{"id":thread,"status":{"type":status,"activeFlags":flags},
                    "cwd":"/work","updatedAt":7,"name":"title","model":"m"}}),
            );
        }
    });
    let mut reader = CodexReader::open(
        CodexInstance {
            instance_id: "fixture".into(),
            executable: PathBuf::from("/usr/bin/python3"),
            code_home: root.clone(),
            cwd: root.clone(),
            socket_path: Some(socket),
        },
        Duration::from_millis(1500),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let status = |reader: &mut CodexReader, id: &str| {
        reader
            .registered_thread_metadata(id, deadline)
            .map(|(row, _)| (row["status"].clone(), row["runtime_status"].clone()))
    };
    let expected: [(&str, Value, Value); 5] = [
        ("running", json!("running"), json!("running")),
        ("waiting", json!("needs_input"), json!("needs_input")),
        ("done", json!("idle"), json!("idle")),
        ("broken", json!("failed"), json!("failed")),
        // notLoaded has no live state: both fields stay null, rollout decides.
        ("unloaded", Value::Null, Value::Null),
    ];
    let observed: Vec<_> = expected
        .iter()
        .map(|(id, _, _)| status(&mut reader, id))
        .collect();
    server.join().unwrap();
    for ((id, expected_status, live), observed) in expected.iter().zip(&observed) {
        let (row, runtime) = observed
            .as_ref()
            .unwrap_or_else(|| panic!("no row for {id}"));
        assert_eq!(row, expected_status, "status of {id}");
        assert_eq!(runtime, live, "runtime status of {id}");
    }
    assert_eq!(
        status(&mut reader, "missing"),
        None,
        "an unknown thread yields no row"
    );
}

#[test]
fn proxy_exchanges_native_websocket_rpc_and_fails_closed() {
    let TestDirectory(root) = &TestDirectory::new();
    let socket = root.join("socket");
    let listener = UnixListener::bind(&socket).unwrap();
    let alias = root.join("alias");
    symlink("socket", &alias).unwrap();
    write_test_proxy(root);
    // Python reads the fixture as app-server from cwd. A concurrent fork
    // may hold a writable descriptor without affecting the interpreter.
    let _writer = fs::OpenOptions::new()
        .write(true)
        .open(root.join("app-server"))
        .unwrap();

    let (ping_answered, pong) = mpsc::channel();
    let home = root.clone();
    let server = thread::spawn(move || {
        let mut websocket = accept_proxy(&listener);
        let id = rpc(&mut websocket, "initialize");
        reply(&mut websocket, id, json!({"codexHome": home}));
        assert!(rpc(&mut websocket, "initialized").is_null());
        websocket.send(Message::Ping(vec![7].into())).unwrap();
        assert_eq!(websocket.read().unwrap(), Message::Pong(vec![7].into()));
        ping_answered.send(()).unwrap();
        let id = rpc(&mut websocket, "thread/list");
        reply(&mut websocket, json!(999), json!({}));
        reply(
            &mut websocket,
            id,
            json!({"data": [{"id": "fixture-thread"}]}),
        );
        drop(websocket);

        let mut wrong_profile = accept_proxy(&listener);
        let id = rpc(&mut wrong_profile, "initialize");
        reply(
            &mut wrong_profile,
            id,
            json!({"codexHome": home.join("other")}),
        );
    });
    let process = CodexInstance {
        instance_id: "fixture-instance".into(),
        executable: PathBuf::from("/usr/bin/python3"),
        code_home: root.clone(),
        cwd: root.clone(),
        socket_path: Some(alias),
    };
    let timeout = Duration::from_secs(3);
    let mut reader = CodexReader::open(process.clone(), timeout).unwrap();
    assert_eq!(reader.instance_id(), "fixture-instance");
    pong.recv_timeout(timeout).unwrap();
    assert_eq!(
        reader.list_threads(None, 1).unwrap().data[0].id,
        "fixture-thread"
    );
    drop(reader);
    assert!(matches!(
        CodexReader::open(process.clone(), timeout),
        Err(CodexReadError::ProfileMismatch { .. })
    ));
    server.join().unwrap();
    assert!(matches!(
        CodexConnection::open(process),
        Err(OpenError::Proxy(_))
    ));
    assert_eq!(
        fs::read_to_string(root.join("launches")).unwrap(),
        "app-server proxy --sock\n".repeat(3)
    );
}

#[test]
fn stalled_pipe_obeys_request_deadline_and_is_not_reused() {
    let root = std::env::temp_dir().join(format!("herder-stalled-pipe-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    // /bin/sh receives `app-server --stdio` and reads this script from cwd.
    // Executing the system shell avoids executing a recently written inode.
    let script = root.join("app-server");
    fs::write(&script, "exec sleep 2\n").unwrap();
    // Model a concurrent fork retaining the fixture's write descriptor.
    let writer_held_by_fork = fs::OpenOptions::new().write(true).open(&script).unwrap();
    let mut connection = CodexConnection::open(CodexInstance {
        instance_id: "test".into(),
        executable: PathBuf::from("/bin/sh"),
        code_home: root.clone(),
        cwd: root.clone(),
        socket_path: None,
    })
    .unwrap();
    drop(writer_held_by_fork);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let first = connection.request(
            "turn/start",
            json!({"input": "x".repeat(1024 * 1024)}),
            Duration::from_millis(100),
        );
        let second = connection.request("turn/start", json!({}), Duration::from_millis(100));
        tx.send((first, second)).unwrap();
    });
    let (first, second) = rx
        .recv_timeout(Duration::from_millis(700))
        .expect("pipe write exceeded deadline");
    assert!(first.is_err());
    assert!(
        matches!(second, Err(RpcError::NotRunning)),
        "broken stream must not be reused: {second:?}"
    );
    let _ = fs::remove_dir_all(root);
}
