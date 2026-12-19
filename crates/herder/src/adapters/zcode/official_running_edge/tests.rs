use super::*;
use crate::adapters::zcode::official_running::Parent;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;

/// Answers one request per connection with the next scripted result.
fn fake_control(listener: UnixListener, results: Vec<Value>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        for result in results {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            let reply = json!({"id": request["id"], "ok": true, "result": result});
            stream.write_all(format!("{reply}\n").as_bytes()).unwrap();
        }
    })
}

#[test]
fn reads_the_running_snapshot_and_native_lineage_over_the_control_socket() {
    let dir = tempfile::Builder::new()
        .prefix("zcode-official-edge-")
        .tempdir()
        .unwrap();
    let server = dir.path().join("server");
    std::fs::create_dir_all(server.join("run")).unwrap();
    let native = dir.path().join("native.sqlite");
    Connection::open(&native)
        .unwrap()
        .execute_batch(
            "create table session(id text primary key, parent_id text, directory text);
             insert into session values('s1','parent-1','/repo');",
        )
        .unwrap();
    let listener = UnixListener::bind(server.join("run").join("control.sock")).unwrap();
    let status = json!({"state": "ready", "pid": 7, "generation": 2});
    let handle = fake_control(
        listener,
        vec![
            status.clone(),
            json!([{"sessionId": "s1", "workspacePath": "/repo"}]),
            status,
        ],
    );

    let running = read(&server, &native).unwrap();
    handle.join().unwrap();

    assert_eq!(running.proof.pid, 7);
    assert_eq!(running.proof.generation, 2);
    assert_eq!(running.entries.len(), 1);
    assert_eq!(running.entries[0].task.session_id, "s1");
    assert_eq!(
        running.entries[0].parent,
        Parent::Known(Some("parent-1".into()))
    );
}

#[test]
fn missing_socket_is_unavailable_and_never_panics() {
    let dir = tempfile::Builder::new()
        .prefix("zcode-official-absent-")
        .tempdir()
        .unwrap();
    let native = dir.path().join("missing.sqlite");
    assert_eq!(read(dir.path(), &native), Err(Unavailable::Transport));
}
