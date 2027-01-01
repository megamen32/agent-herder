use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};

#[test]
fn zcode_launcher_caps_match_its_initialize_handshake() {
    let caps = crate::domain::harness_caps::HarnessCaps::from_init(
        &profile(false, &[]).initialize_result(),
    )
    .unwrap();
    assert!(
        caps.stop_fence
            && caps.stop_check_idle
            && caps.observe_held
            && caps.resume_loaded
            && caps.fleet_bypass
    );
    assert!(
        caps.semantic_recovery
            && caps.quota_fallback
            && caps.inventory
            && caps.native_inventory
            && caps.reconcile_inventory
    );
    assert!(!caps.adopt_running && !caps.retry_busy_writer && !caps.settle_completed);
}

#[test]
fn turn_boundary_flags_and_failure_detail() {
    let fields = json!({"started_at":10,"completed_at":20,"retryable":0,"cancelled_by_user":1,"model_error_type":"network_error","error_message":"lost"});
    let pick = |at| {
        summary(
            Some(at),
            |k| fields[k].as_i64(),
            |k| fields[k].as_str().map(String::from),
        )
    };
    assert!(pick(21).is_none());
    assert_eq!(
        pick(20).unwrap(),
        json!({"startedAt":10,"completedAt":20,"retryable":false,"cancelledByUser":true,"modelErrorType":"network_error","errorMessage":"lost"})
    );
}

#[test]
fn stdio_observes_persisted_tasks_without_starting_a_workspace() {
    let reference = serde_json::from_value(json!({"node":"local","instance_id":"test"})).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let db = Connection::open(&path).unwrap();
    db.execute_batch("create table tasks(task_id,workspace_path,title,task_status,model,created_at,updated_at,deleted,archived);
        insert into tasks values('task','/repo','T','completed',null,1,2,0,0);
        create table session(id,directory,time_updated);
        insert into session values('task','/repo',3);
        create table turn_usage(session_id,turn_id,started_at,completed_at,status);
        insert into turn_usage values('task','old',1,20,'error'),('task','a',2,5,'error'),('task','b',2,5,'error'),('task','c',2,4,'error');
        create table session_input(session_id,time_created);
        create table message(session_id,data,sequence,time_updated);").unwrap();
    assert_eq!(last_turn(&db, "task").unwrap().unwrap()["turnId"], "b");
    assert_eq!(last_turn(&db, "missing").unwrap(), None);
    db.execute("insert into session_input values('task',6)", [])
        .unwrap();
    assert_eq!(last_turn(&db, "task").unwrap(), None);
    let observer = Observer {
        instance: ZcodeInstance::new(reference, dir.path().into()).unwrap(),
        tasks: path.clone(),
        native: path,
        window_ms: 300000,
        cold_queue: None,
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let input=br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"harness":"zcode","ahapVersion":"0.1"}}
{"jsonrpc":"2.0","id":2,"method":"init","params":{}}
{"jsonrpc":"2.0","id":3,"method":"listSessions","params":{"options":{"cwd":"/repo","limit":1}}}
{"jsonrpc":"2.0","id":4,"method":"getSession","params":{"id":"task"}}
{"jsonrpc":"2.0","id":5,"method":"listActiveSessions","params":{}}
{"jsonrpc":"2.0","id":6,"method":"resumeQueueProcessing","params":{}}
"#;
    let mut out = vec![];
    stdio::serve(
        &Profile::new("zcode", METHODS).unwrap(),
        &input[..],
        &mut out,
        |call| rt.block_on(observer.invoke(call, &|_| None)),
    )
    .unwrap();
    let replies: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        replies[0]["result"]["capabilities"]["methods"],
        json!(METHODS)
    );
    assert_eq!(replies[2]["result"][0]["status"], "stopped");
    assert_eq!(replies[3]["result"]["id"], "task");
    assert_eq!(replies[4]["result"], json!([]));
    assert_eq!(replies[5]["error"]["code"], -32601);
}
use AgentStatus::*;

#[test]
fn persisted_activity_and_lifecycle() {
    for (raw, task, native, mark, tail, want) in [
        ("running", 1, 999000, None, 0, Running),
        ("running", 940000, 0, None, 0, Running),
        ("running", 700000, 0, None, 0, Idle),
        ("running", 940000, 970000, Some((Idle, 980000)), 0, Idle),
        ("running", 940000, 0, Some((Stopped, 990000)), 0, Stopped),
        ("completed", 940000, 0, Some((Running, 995000)), 0, Running),
        ("running", 1, 1, Some((Running, 700000)), 0, Idle),
        ("running", 1, 1, Some((Running, 999999)), 0, Running),
        ("running", 1, 999999, Some((Idle, 998998)), 0, Running),
        ("waiting", 1, 0, Some((Running, 999999)), 999999, NeedsInput),
        ("ERROR", 1, 0, None, 999999, Error),
        ("completed", 999999, 999999, None, 999999, Stopped),
        ("completed", 1, 0, None, 0, Stopped),
        ("running", 1, 0, None, 999999, Running),
    ] {
        assert_eq!(status(raw, task, native, mark, tail, 1000000, 300000), want);
    }
    for raw in ["aborted", "cancelled", "canceled", "stopped"] {
        assert_eq!(status(raw, 1, 0, None, 999999, 1000000, 300000), Idle);
    }
}

#[test]
fn terminal_or_explicit_state_skips_last_message_read_without_changing_status() {
    for raw in [
        "completed",
        "ABORTED",
        "cancelled",
        "canceled",
        "stopped",
        "ERROR",
        "waiting",
        "NEEDS_INPUT",
    ] {
        let skipped = tail_for_status(raw, || panic!("unused tail must not be read"));
        assert_eq!(skipped, 0);
        for mark in [None, Some((Running, 999_999)), Some((Idle, 999_999))] {
            for native in [0, 999_999] {
                assert_eq!(
                    status(raw, 999_990, native, mark, skipped, 1_000_000, 300_000),
                    status(raw, 999_990, native, mark, 999_999, 1_000_000, 300_000),
                );
            }
        }
    }
    let count = std::cell::Cell::new(0);
    for raw in ["running", "unknown", ""] {
        let tail = tail_for_status(raw, || {
            count.set(count.get() + 1);
            999_999
        });
        assert_eq!(status(raw, 1, 0, None, tail, 1_000_000, 300_000), Running);
    }
    assert_eq!(count.get(), 3);
}

#[test]
fn projects_require_native_catalog_and_ids() {
    for bad in [json!({}), json!({"projects":[{"id":" "}]})] {
        assert!(projects(&bad).is_err());
    }
    assert_eq!(projects(&json!({"projects":[{"id":"p1","name":"Alpha","hostId":"local"},{"id":"p2","title":"Beta"},{"id":"p3","roots":[{"rootPath":"/repo"}]},{"id":"p4"}]})).unwrap(),json!([{"id":"p1","name":"Alpha"},{"id":"p2","name":"Beta"},{"id":"p3","name":"/repo"},{"id":"p4","name":"p4"}]));
}

#[test]
fn existing_runtime_only() {
    let row:AgentSession=serde_json::from_value(json!({"id":"task","hostId":"local","harness":"zcode","title":"T","cwd":"/repo","lastActivity":"2026-01-01T00:00:00Z","status":"running","needsPermission":false})).unwrap();
    let mut obs = json!({"available":true,"sessionId":"task","observedAt":"2026-01-01T00:00:00Z","pendingRequestCount":0,"eventSeq":1,"stateRevision":9});
    assert!(active(row.clone(), &obs).unwrap().is_none());
    obs["activeTurnId"] = json!("new-turn");
    let live = active(row.clone(), &obs).unwrap().unwrap();
    assert_eq!(live.status, Running);
    let meta = live.meta.unwrap();
    assert_eq!(meta["activityExpiresAt"], "2026-01-01T00:00:15.000Z");
    assert_eq!(meta["activeTurnId"], "new-turn");
    obs["pendingRequestCount"] = json!(1);
    let pending = active(row.clone(), &obs).unwrap().unwrap();
    assert_eq!(
        (pending.status, pending.needs_permission),
        (NeedsInput, true)
    );
    obs["available"] = json!(false);
    assert!(active(row.clone(), &obs).is_err());
    obs["available"] = json!(true);
    obs["sessionId"] = json!("foreign");
    assert!(active(row, &obs).is_err());
}

#[test]
fn archive_session_is_advertised_by_the_observer_profile() {
    let methods = profile(false, &[]).initialize_result()["capabilities"]["methods"].clone();
    assert!(
        methods
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m == "archiveSession")
    );
}

#[test]
fn permission_methods_are_advertised_by_the_observer_profile() {
    let methods = profile(false, &[]).initialize_result()["capabilities"]["methods"].clone();
    let methods = methods.as_array().unwrap();
    for name in ["getPermissionState", "respondPermission", "setPermissions"] {
        assert!(methods.iter().any(|m| m == name), "{name}");
    }
}

#[test]
fn stdio_serves_native_transcript_and_refuses_out_of_range_limit() {
    let reference = serde_json::from_value(json!({"node":"local","instance_id":"test"})).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("native.sqlite");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        r#"create table session(id, revert, time_deleted, directory);
        insert into session values('task',null,null,'/repo');
        create table message(id,session_id,data,sequence,time_created,time_updated);
        insert into message values('m1','task','{"role":"user","messageId":"m1"}',1,10,11);
        create table part(id,session_id,message_id,data,sequence,time_created,time_updated);
        insert into part values('p1','task','m1','{"type":"text","text":"hi"}',1,10,11);"#,
    )
    .unwrap();
    drop(db);
    let observer = Observer {
        instance: ZcodeInstance::new(reference, dir.path().into()).unwrap(),
        tasks: path.clone(),
        native: path,
        window_ms: 300000,
        cold_queue: None,
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let input = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"harness":"zcode","ahapVersion":"0.1"}}
{"jsonrpc":"2.0","id":2,"method":"init","params":{}}
{"jsonrpc":"2.0","id":3,"method":"getRawTranscript","params":{"id":"task"}}
{"jsonrpc":"2.0","id":4,"method":"getSessionMessages","params":{"id":"task","limit":201}}
"#;
    let mut out = vec![];
    stdio::serve(
        &Profile::new("zcode", METHODS).unwrap(),
        &input[..],
        &mut out,
        |call| rt.block_on(observer.invoke(call, &|_| None)),
    )
    .unwrap();
    let replies: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let export = &replies[2]["result"];
    assert_eq!(export["complete"], true);
    assert_eq!(export["timestampCoverage"], "native");
    let bytes = STANDARD
        .decode(export["bytes_base64"].as_str().unwrap())
        .unwrap();
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(doc["schema"], native_transcript::SCHEMA);
    assert_eq!(doc["messages"][0]["parts"][0]["text"], "hi");
    assert_eq!(replies[3]["error"]["code"], -32602);
}

fn cold_observer(dir: &std::path::Path, cold: bool) -> Observer {
    let reference = serde_json::from_value(json!({"node":"local","instance_id":"test"})).unwrap();
    let tasks = dir.join("tasks.sqlite");
    Connection::open(&tasks).unwrap().execute_batch(
        "create table tasks(task_id,workspace_path,title,task_status,model,created_at,updated_at,deleted,archived);
        insert into tasks values('s1','/repo','T','completed',null,1,2,0,0);",
    ).unwrap();
    Observer {
        instance: ZcodeInstance::new(reference, dir.into()).unwrap(),
        tasks,
        native: crate::adapters::zcode::cold_read::tests::native_db(dir),
        window_ms: 300000,
        cold_queue: cold.then(|| ColdQueue {
            held: Box::new(|_| Some(false)),
        }),
    }
}

#[test]
fn cold_read_is_advertised_only_with_its_source_and_fails_open_when_runtime_is_absent() {
    let input = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"harness":"zcode","ahapVersion":"0.1"}}
{"jsonrpc":"2.0","id":2,"method":"init","params":{}}
{"jsonrpc":"2.0","id":3,"method":"getQueuedContinuationState","params":{"id":"s1"}}
"#;
    let run = |cold: bool| {
        let dir = tempfile::tempdir().unwrap();
        let observer = cold_observer(dir.path(), cold);
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mut out = vec![];
        stdio::serve(&profile(cold, &[]), &input[..], &mut out, |call| {
            rt.block_on(observer.invoke(call, &|_| None))
        })
        .unwrap();
        String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>()
    };
    let wired = run(true);
    assert_eq!(
        wired[0]["result"]["capabilities"]["nativeAutomaticContinuation"],
        cold_continuation::CONTRACT
    );
    assert!(
        wired[0]["result"]["capabilities"]["methods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m == "getQueuedContinuationState")
    );
    assert_eq!(wired[2]["result"]["id"], "s1");
    assert_eq!(wired[2]["result"]["meta"]["nativeStateObserved"], false);
    assert!(
        wired[2]["result"]["meta"]
            .get("nativeColdContinuation")
            .is_none()
    );

    let unwired = run(false);
    assert_eq!(
        unwired[0]["result"]["capabilities"]["nativeAutomaticContinuation"],
        "unsupported-no-idle-admission-v1"
    );
    assert!(
        !unwired[0]["result"]["capabilities"]["methods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m == "getQueuedContinuationState")
    );
    assert_eq!(unwired[2]["error"]["code"], -32601);
}

#[test]
fn official_control_socket_marks_a_stored_task_running_in_get_and_list() {
    use std::io::{BufRead, BufReader, Write};
    let reference = serde_json::from_value(json!({"node":"local","instance_id":"test"})).unwrap();
    let dir = tempfile::Builder::new()
        .prefix("zcode-official-overlay-")
        .tempdir()
        .unwrap();
    let path = dir.path().join("db.sqlite");
    Connection::open(&path).unwrap().execute_batch(
        "create table tasks(task_id,workspace_path,title,task_status,model,created_at,updated_at,deleted,archived);
        insert into tasks values('task','/repo','T','completed',null,1,2,0,0);
        create table session(id,parent_id,directory,time_updated);
        insert into session values('task',null,'/repo',3);
        create table turn_usage(session_id,turn_id,started_at,completed_at,status);
        create table session_input(session_id,time_created);
        create table message(session_id,data,sequence,time_updated);",
    ).unwrap();
    std::fs::create_dir_all(dir.path().join("run")).unwrap();
    let listener =
        std::os::unix::net::UnixListener::bind(dir.path().join("run").join("control.sock"))
            .unwrap();
    let status = json!({"state":"ready","pid":7,"generation":1});
    let tasks = json!([{"sessionId":"task","workspacePath":"/repo"}]);
    // Two observed calls (get, then list), each reading status, tasks, status.
    let scripted: Vec<Value> = [&status, &tasks, &status]
        .into_iter()
        .cycle()
        .take(6)
        .cloned()
        .collect();
    let control = std::thread::spawn(move || {
        for result in scripted {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            let reply = json!({"id": request["id"], "ok": true, "result": result});
            stream.write_all(format!("{reply}\n").as_bytes()).unwrap();
        }
    });
    let observer = Observer {
        instance: ZcodeInstance::new(reference, dir.path().into()).unwrap(),
        tasks: path.clone(),
        native: path,
        window_ms: 300000,
        cold_queue: None,
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let input = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"harness":"zcode","ahapVersion":"0.1"}}
{"jsonrpc":"2.0","id":2,"method":"init","params":{}}
{"jsonrpc":"2.0","id":3,"method":"getSession","params":{"id":"task"}}
{"jsonrpc":"2.0","id":4,"method":"listSessions","params":{"options":{"cwd":"/repo"}}}
"#;
    let mut out = vec![];
    stdio::serve(
        &Profile::new("zcode", METHODS).unwrap(),
        &input[..],
        &mut out,
        |call| rt.block_on(observer.invoke(call, &|_| None)),
    )
    .unwrap();
    let replies: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies[2]["result"]["status"], "running");
    assert_eq!(replies[2]["result"]["meta"]["nativeRuntimePid"], 7);
    assert_eq!(replies[3]["result"][0]["id"], "task");
    assert_eq!(replies[3]["result"][0]["status"], "running");
    assert_eq!(replies[3]["result"][0]["meta"]["nativeParentKnown"], true);
    assert!(
        replies[3]["result"][0]["meta"]
            .get("parentSessionId")
            .is_none()
    );
    control.join().unwrap();
}

#[test]
fn list_cwd_filter_normalizes_after_observing_persisted_rows() {
    let reference = serde_json::from_value(json!({"node":"local","instance_id":"test"})).unwrap();
    let dir = tempfile::Builder::new()
        .prefix("zcode-cwd-normalize-")
        .tempdir()
        .unwrap();
    let path = dir.path().join("db.sqlite");
    Connection::open(&path).unwrap().execute_batch(
        "create table tasks(task_id,workspace_path,title,task_status,model,created_at,updated_at,deleted,archived);
        insert into tasks values('task','/repo','T','completed','m1',1,2,0,0);
        create table session(id,directory,time_updated);
        insert into session values('task','/repo',3);
        create table turn_usage(session_id,turn_id,started_at,completed_at,status);
        create table session_input(session_id,time_created);
        create table message(session_id,data,sequence,time_updated);",
    )
    .unwrap();
    let observer = Observer {
        instance: ZcodeInstance::new(reference, dir.path().into()).unwrap(),
        tasks: path.clone(),
        native: path,
        window_ms: 300000,
        cold_queue: None,
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let input = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"harness":"zcode","ahapVersion":"0.1"}}
{"jsonrpc":"2.0","id":2,"method":"init","params":{}}
{"jsonrpc":"2.0","id":3,"method":"listSessions","params":{"options":{"cwd":"/repo/"}}}
"#;
    let mut out = vec![];
    stdio::serve(
        &Profile::new("zcode", METHODS).unwrap(),
        &input[..],
        &mut out,
        |call| rt.block_on(observer.invoke(call, &|_| None)),
    )
    .unwrap();
    let replies: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies[2]["result"].as_array().map(Vec::len), Some(1));
    assert_eq!(replies[2]["result"][0]["id"], "task");
    assert_eq!(replies[2]["result"][0]["model"], "m1");
}

#[test]
fn list_reuses_unchanged_task_stamp_until_a_zcode_event() {
    let reference = serde_json::from_value(json!({"node":"local","instance_id":"test"})).unwrap();
    let dir = tempfile::Builder::new()
        .prefix("zcode-cached-list-")
        .tempdir()
        .unwrap();
    let path = dir.path().join("db.sqlite");
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            "create table tasks(task_id,workspace_path,title,task_status,model,created_at,updated_at,deleted,archived);
             insert into tasks values('task','/repo','T','completed',null,1,2,0,0);
             create table session(id,directory,time_updated);
             insert into session values('task','/repo',3);
             create table turn_usage(session_id,turn_id,started_at,completed_at,status);
             create table session_input(session_id,time_created);
             create table message(session_id,data,sequence,time_updated);",
        )
        .unwrap();
    let observer = Observer {
        instance: ZcodeInstance::new(reference, dir.path().into()).unwrap(),
        tasks: path.clone(),
        native: path.clone(),
        window_ms: 300000,
        cold_queue: None,
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let list = |observer: &Observer| {
        let input = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"harness":"zcode","ahapVersion":"0.1"}}
{"jsonrpc":"2.0","id":2,"method":"init","params":{}}
{"jsonrpc":"2.0","id":3,"method":"listSessions","params":{"options":{"cwd":"/repo"}}}
"#;
        let mut out = vec![];
        stdio::serve(
            &Profile::new("zcode", METHODS).unwrap(),
            &input[..],
            &mut out,
            |call| rt.block_on(observer.invoke(call, &|_| None)),
        )
        .unwrap();
        let replies: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        replies[2].clone()
    };
    let first = list(&observer);
    assert_eq!(first["result"][0]["id"], "task", "{first}");
    let metadata = std::fs::metadata(&path).unwrap();
    let before = crate::file_stamp::stamp(&metadata);
    Connection::open(&path)
        .unwrap()
        .execute_batch("update tasks set title='U' where task_id='task';")
        .unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(metadata.modified().unwrap())
        .unwrap();
    assert_eq!(
        crate::file_stamp::stamp(&std::fs::metadata(&path).unwrap()),
        before
    );
    let cached = list(&observer);
    assert_eq!(cached["result"][0]["title"], "T", "{cached}");
    let event = serde_json::from_value(json!({
        "kind":"session.updated", "harness":"zcode", "sessionId":"task"
    }))
    .unwrap();
    note_event(&observer.tasks, &observer.native, &event);
    let refreshed = list(&observer);
    assert_eq!(refreshed["result"][0]["title"], "U", "{refreshed}");
}

#[test]
fn task_selection_and_session_projection_use_only_observed_facts() {
    let first = TaskFact {
        id: "a".into(),
        workspace_path: "/index/".into(),
        title: "first".into(),
        status: "completed".into(),
        updated_at: 20,
        model: None,
    };
    let mut duplicate = first.clone();
    duplicate.title = "duplicate".into();
    let mut other = first.clone();
    other.id = "b".into();
    let tasks = [first, duplicate, other];
    let all = select_tasks(&tasks, None);
    assert_eq!(
        all.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
        ["a", "b"]
    );
    let selected = select_tasks(&tasks, Some("a"));
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].title, "first");
    for (directory, expected) in [
        (None, "/index"),
        (Some(""), "/index"),
        (Some("/native/"), "/native"),
    ] {
        let row = project_session(
            selected[0],
            NativeFact {
                directory: directory.map(str::to_owned),
                updated: 40,
                ..NativeFact::default()
            },
            "node",
            None,
            100,
            300,
        )
        .unwrap();
        assert_eq!(row.cwd, expected);
    }
    assert!(
        project_session(
            selected[0],
            NativeFact {
                directory: Some("relative".into()),
                ..NativeFact::default()
            },
            "node",
            None,
            100,
            300
        )
        .is_err()
    );
}

#[test]
fn memo_keys_scope_tasks_and_native_tail_modes() {
    let db = Path::new("/db");
    assert_eq!(tasks_key(db), "tasks:/db");
    assert_eq!(native_key(db, "a", true), "native:/db:a:1");
    assert_eq!(native_key(db, "a", false), "native:/db:a:0");
    assert_ne!(native_key(db, "b", true), native_key(db, "a", true));
}
