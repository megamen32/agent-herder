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

#[test]
fn budget_is_the_time_left_until_the_absolute_deadline() {
    let start = std::time::Instant::now();
    let deadline = start + Duration::from_millis(1500);
    let cases = [
        (start, Some(Duration::from_millis(1500))),
        (
            start + Duration::from_millis(400),
            Some(Duration::from_millis(1100)),
        ),
        (start + Duration::from_millis(1500), None),
        (start + Duration::from_millis(1600), None),
    ];
    for (now, expected) in cases {
        assert_eq!(budget(deadline, now), expected, "{now:?}");
    }
}

#[test]
fn framed_returns_the_line_through_its_newline_only() {
    let cases: [(&[u8], Option<&[u8]>); 4] = [
        (b"{\"ok\":true}\n", Some(b"{\"ok\":true}\n")),
        (b"{\"ok\":true}\nextra", Some(b"{\"ok\":true}\n")),
        (b"{\"ok\":", None),
        (b"", None),
    ];
    for (input, expected) in cases {
        assert_eq!(framed(input), expected, "{input:?}");
    }
}

#[test]
fn a_trickle_that_never_completes_the_line_is_unavailable_at_the_deadline() {
    let dir = tempfile::Builder::new()
        .prefix("zcode-official-trickle-")
        .tempdir()
        .unwrap();
    let server = dir.path().join("server");
    std::fs::create_dir_all(server.join("run")).unwrap();
    let native = dir.path().join("missing.sqlite");
    let listener = UnixListener::bind(server.join("run").join("control.sock")).unwrap();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        let _ = BufReader::new(&stream).read_line(&mut line);
        for _ in 0..8 {
            if stream.write_all(b"x").is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });

    let started = std::time::Instant::now();
    let result = read(&server, &native);
    let elapsed = started.elapsed();

    assert_eq!(result, Err(Unavailable::Transport));
    assert!(elapsed < Duration::from_millis(3000), "took {elapsed:?}");
}
