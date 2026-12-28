#[test]
fn workflow_status_read_needs_only_thread_read() {
    use std::fs;
    let directory = tempfile::tempdir().unwrap();
    // Keep the fixture as data; execute the stable interpreter, as create.rs does.
    let script = directory.path().join("app-server");
    fs::write(&script, "#!/usr/bin/python3\nimport json, os, sys\nfor line in sys.stdin:\n r=json.loads(line)\n if 'id' not in r: continue\n m=r['method']; p=r['params']\n if m == 'initialize': result={'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}\n elif m == 'thread/read': result={'thread':{'id':p['threadId'],'status':{'type':'idle'}}}\n else: raise Exception(m)\n print(json.dumps({'id':r['id'],'result':result}), flush=True)\n").unwrap();
    let mut reader = CodexReader::open(
        CodexInstance {
            instance_id: "test".into(),
            executable: PathBuf::from("/usr/bin/python3"),
            code_home: directory.path().to_owned(),
            cwd: directory.path().to_owned(),
            socket_path: None,
        },
        Duration::from_secs(2),
    )
    .unwrap();
    assert_eq!(
        reader.read_thread_status("child").unwrap()["status"]["type"],
        "idle"
    );
}

#[test]
fn workflow_read_reopens_exited_stdio_reader() {
    let home = tempfile::tempdir().unwrap();
    let script = home.path().join("app-server");
    fs::write(
        &script,
        r#"#!/usr/bin/python3
import json, os, sys
home = os.path.realpath(os.environ['CODEX_HOME'])
for line in sys.stdin:
    req = json.loads(line)
    if 'id' not in req: continue
    if req['method'] == 'fixture/exit': break
    if req['method'] == 'initialize': result = {'codexHome': home}
    elif req['method'] == 'thread/turns/list':
        result = {'data': [{'id': 'turn', 'status': 'inProgress'}], 'nextCursor': None}
    elif req['method'] == 'thread/items/list': result = {'data': [], 'nextCursor': None}
    else: raise AssertionError(req)
    print(json.dumps({'id': req['id'], 'result': result}), flush=True)
"#,
    )
    .unwrap();
    let mut reader = CodexReader::open(
        CodexInstance {
            instance_id: "fixture".into(),
            executable: PathBuf::from("/usr/bin/python3"),
            code_home: home.path().into(),
            cwd: home.path().into(),
            socket_path: None,
        },
        Duration::from_secs(2),
    )
    .unwrap();
    assert!(
        reader
            .connection
            .request("fixture/exit", json!({}), Duration::from_secs(2))
            .is_err()
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while reader.connection.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        reader.read_workflow_turn("thread", Some("turn")).unwrap()["turns"][0]["id"],
        "turn"
    );
}

#[test]
fn a_turn_page_is_read_oldest_first() {
    let page = [
        json!({"id":"new"}),
        json!({"id":"mid"}),
        json!({"id":"old"}),
    ];
    let ids: Vec<_> = oldest_first(&page)
        .iter()
        .map(|turn| turn["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids, ["old", "mid", "new"]);
}

#[test]
fn optional_index_summary_is_one_rpc_with_an_absolute_budget_and_no_late_result() {
    let start = Instant::now();
    let deadline = start + Duration::from_millis(250);
    let clock = std::cell::Cell::new(start);
    let calls = std::cell::Cell::new(0);
    let result = index_turn_summary(
        "thread",
        deadline,
        || clock.get(),
        |method, params, timeout| {
            calls.set(calls.get() + 1);
            assert_eq!(method, "thread/turns/list");
            assert_eq!(params["threadId"], "thread");
            assert_eq!(params["itemsView"], "summary");
            assert_eq!(timeout, Duration::from_millis(250));
            clock.set(start + Duration::from_millis(249));
            Ok(json!({"data":[{"id":"new"},{"id":"old"}]}))
        },
    )
    .unwrap();
    assert_eq!(calls.get(), 1);
    assert_eq!(result["turns"], json!([{"id":"old"},{"id":"new"}]));
    assert!(matches!(
        index_turn_summary(
            "thread",
            deadline,
            || deadline,
            |_, _, _| panic!("expired observation cannot issue RPC")
        ),
        Err(CodexReadError::ReceiptDeadline)
    ));
    clock.set(start);
    let late = index_turn_summary(
        "thread",
        deadline,
        || clock.get(),
        |_, _, _| {
            clock.set(deadline);
            Ok(json!({"data":[]}))
        },
    );
    assert!(matches!(late, Err(CodexReadError::ReceiptDeadline)));
    let failed_calls = std::cell::Cell::new(0);
    let failed = index_turn_summary(
        "thread",
        deadline,
        || start,
        |_, _, _| {
            failed_calls.set(failed_calls.get() + 1);
            Err(CodexReadError::Rpc(RpcError::NotRunning))
        },
    );
    assert!(failed.is_err());
    assert_eq!(failed_calls.get(), 1, "optional metadata is never retried");
}

use super::*;

#[test]
fn refreshes_only_stale_paginated_history_errors() {
    let stale = RpcError::Remote {
        request_id: 1,
        code: Some(-32600),
        message: "invalid paginated history lineage for thread: missing source rollout".into(),
    };
    assert!(is_stale_history_lineage(&stale));
    let other = RpcError::Remote {
        request_id: 1,
        code: Some(-32600),
        message: "invalid request".into(),
    };
    assert!(!is_stale_history_lineage(&other));
}
