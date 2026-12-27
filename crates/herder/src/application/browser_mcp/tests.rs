use super::config::*;
use super::stdio::*;
use crate::application::browser_chat_parent::BrowserMcp;
use crate::application::completion::ParentSinkError;
use serde_json::json;
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[test]
fn persistent_stdio_disables_optional_answer_observers() {
    let mcp = PersistentStdioBrowserMcp::new(Vec::new(), "fixture".into());
    assert!(!mcp.supports_parallel_calls());
    assert!(
        mcp.session.lock().unwrap().is_none(),
        "capability must not start a child"
    );
}

#[test]
fn persistent_stdio_restarts_after_eof_without_replaying_a_call() {
    let script = std::env::temp_dir().join(format!(
        "herder-bezbrowser-stdio-{}-{}.sh",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let source = "while IFS= read -r line; do id=$(printf '%s' \"$line\" | sed -n 's/.*\\\"id\\\":[[:space:]]*\\([0-9][0-9]*\\).*/\\1/p'); if [ -n \"$id\" ]; then echo \"{\\\"jsonrpc\\\":\\\"2.0\\\",\\\"id\\\":$id,\\\"result\\\":{\\\"structuredContent\\\":{\\\"ok\\\":true}}}\"; case \"$line\" in *'\\\"method\\\":\\\"tools/call\\\"'*) exit 0;; esac; fi; done\n";
    std::fs::write(&script, source).unwrap();
    let mcp = PersistentStdioBrowserMcp::new(
        vec!["sh".into(), script.to_string_lossy().into_owned()],
        "test-client".into(),
    );
    assert_eq!(mcp.call("first", json!({})).unwrap()["ok"], true);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(mcp.call("second", json!({})).unwrap()["ok"], true);
    let _ = std::fs::remove_file(script);
}

#[test]
fn persistent_stdio_reads_a_browser_task_before_returning() {
    let script = std::env::temp_dir().join(format!(
        "herder-bezbrowser-task-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let source = r#"import json, sys
for line in sys.stdin:
    value = json.loads(line)
    method = value.get("method")
    if method == "initialize":
        result = {"protocolVersion": "2025-06-18"}
    elif method == "tools/call":
        result = {"resultType": "task", "taskId": "task-1", "status": "working"}
    elif method == "tasks/get":
        result = {"resultType": "complete", "status": "completed", "result": {"structuredContent": {"ok": True}}}
    else:
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": value["id"], "result": result}), flush=True)
"#;
    std::fs::write(&script, source).unwrap();
    let mcp = PersistentStdioBrowserMcp::new(
        vec!["python3".into(), "-c".into(), source.into()],
        "test-client".into(),
    );
    assert_eq!(mcp.call("task-tool", json!({})).unwrap()["ok"], true);
    let _ = std::fs::remove_file(script);
}

#[test]
fn persistent_stdio_returns_task_rpc_errors_without_dropping_the_session() {
    let source = r#"import json, sys
failed = False
for line in sys.stdin:
    value = json.loads(line)
    method = value.get("method")
    if method == "initialize":
        response = {"jsonrpc":"2.0", "id":value["id"], "result":{"protocolVersion":"2025-06-18"}}
    elif method == "tools/call":
        response = {"jsonrpc":"2.0", "id":value["id"], "result":{"taskId":"task-1"}}
    elif method == "tasks/get" and not failed:
        failed = True
        response = {"jsonrpc":"2.0", "id":value["id"], "error":{"code":-32000,"message":"unsupported tasks"}}
    elif method == "tasks/get":
        response = {"jsonrpc":"2.0", "id":value["id"], "result":{"status":"completed","result":{"structuredContent":{"ok":True}}}}
    else:
        continue
    print(json.dumps(response), flush=True)
"#;
    let mcp = PersistentStdioBrowserMcp::new(
        vec!["python3".into(), "-c".into(), source.into()],
        "test-client".into(),
    );

    let error = mcp.call("task-tool", json!({})).unwrap_err();
    assert_eq!(error.code, "browser_chat_rpc_error");
    assert_eq!(error.message, "unsupported tasks");
    assert_eq!(mcp.call("task-tool", json!({})).unwrap()["ok"], true);
    assert!(!should_drop_stdio_session(&error));
}

#[test]
fn polling_transport_errors_mark_the_stdio_session_for_drop() {
    assert!(should_drop_stdio_session(&ParentSinkError::unknown(
        "browser_chat_transport_unknown"
    )));
    assert!(!should_drop_stdio_session(&ParentSinkError::unknown(
        "browser_chat_rpc_error"
    )));
}

#[test]
fn failed_initialize_does_not_receive_initialized_notification() {
    let root = std::env::temp_dir().join(format!(
        "herder-bezbrowser-init-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    let script = root.join("server.sh");
    let marker = root.join("initialized");
    let source = "while IFS= read -r line; do case \"$line\" in *'\"method\":\"initialize\"'*) printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-1,\"message\":\"rejected\"}}' ;; *'\"method\":\"notifications/initialized\"'*) printf initialized > '".to_owned()
        + &marker.to_string_lossy()
        + "' ;; esac; done\n";
    std::fs::write(&script, source).unwrap();
    let mcp = PersistentStdioBrowserMcp::new(
        vec!["sh".into(), script.to_string_lossy().into_owned()],
        "test-client".into(),
    );

    assert_eq!(
        mcp.call("never", json!({})).unwrap_err().code,
        "browser_chat_unreachable"
    );
    assert!(!marker.exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn response_notifications_do_not_extend_the_call_deadline() {
    let (send, receive) = mpsc::channel();
    for id in 0..100_000 {
        send.send(ReceivedFrame { value: json!({"id": id}), bytes: 12 }).unwrap();
    }
    let started = Instant::now();
    let error =
        receive_response(&receive, u64::MAX, started + Duration::from_millis(20), &mut None).unwrap_err();
    assert_eq!(error.code, "browser_chat_transport_unknown");
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[cfg(unix)]
#[test]
fn blocked_stdin_write_has_a_deadline() {
    let mut child = std::process::Command::new("sh")
        .args(["-c", "sleep 2"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let started = Instant::now();
    let error = write_json(
        &mut stdin,
        &json!({"payload": "x".repeat(8 * 1024 * 1024)}),
        started + Duration::from_millis(20),
    )
    .unwrap_err();
    assert_eq!(error.code, "browser_chat_transport_unknown");
    assert!(started.elapsed() < Duration::from_secs(1));
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
#[test]
fn loader_rejects_a_config_that_is_readable_by_other_users() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("bezbrowser.json");
    std::fs::write(
        &path,
        r#"{"browser_id":"browser","stdio_command":["true"]}"#,
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        load(&path),
        Err(error) if error == "bezbrowser config is untrusted"
    ));
}

#[test]
fn endpoint_requires_tls_except_for_literal_loopback() {
    assert!(valid_endpoint("https://remote.example/mcp"));
    assert!(!valid_endpoint("http://remote.example/mcp"));
    assert!(valid_endpoint("http://127.0.0.1:8080/mcp"));
    assert!(valid_endpoint("http://[::1]:8080/mcp"));
}

#[test]
fn config_formatting_does_not_change_the_bezbrowser_namespace() {
    let compact: ConfigFile = serde_json::from_str(
        r#"{"browser_id":"browser","endpoint":"https://one","client_id":"herder-browser"}"#,
    )
    .unwrap();
    let formatted: ConfigFile = serde_json::from_str(
        r#"{
                "client_id": "herder-browser",
                "endpoint": "https://one",
                "browser_id": "browser"
            }"#,
    )
    .unwrap();
    assert_eq!(
        namespace(&configured_browser_id(&compact).unwrap(), &compact),
        namespace(&configured_browser_id(&formatted).unwrap(), &formatted)
    );
    let other_endpoint: ConfigFile = serde_json::from_str(
        r#"{"browser_id":"browser","endpoint":"https://two","client_id":"herder-browser"}"#,
    )
    .unwrap();
    assert_ne!(
        namespace(&configured_browser_id(&compact).unwrap(), &compact),
        namespace(
            &configured_browser_id(&other_endpoint).unwrap(),
            &other_endpoint
        )
    );
}

#[test]
fn callback_route_config_supplies_the_owner_browser_id() {
    let config: ConfigFile = serde_json::from_str(
        r#"{
                "stdio_command":["ssh","macm1"],
                "client_id":"herder-server-100",
                "routes":{"*":{
                    "browser_id":"browser",
                    "url_prefix":"https://claude.ai/project",
                    "composer_label":"Write your prompt"
                }}
            }"#,
    )
    .unwrap();
    assert_eq!(configured_browser_id(&config).unwrap(), "browser");

    let conflicting: ConfigFile = serde_json::from_str(
        r#"{
                "browser_id":"other",
                "routes":{"*":{
                    "browser_id":"browser",
                    "url_prefix":"https://claude.ai/project",
                    "composer_label":"Write your prompt"
                }}
            }"#,
    )
    .unwrap();
    assert_eq!(
        configured_browser_id(&conflicting),
        Err("bezbrowser config has conflicting browser ids".into())
    );
}

/// A long call on the main client must not hold a listing back.
#[test]
fn a_slow_page_call_does_not_block_a_listing() {
    let source = r#"import json, sys, time
for line in sys.stdin:
    value = json.loads(line)
    method = value.get("method")
    if method == "initialize":
        result = {"protocolVersion": "2025-06-18"}
    elif method == "tools/call":
        if value["params"]["name"] == "browser_evaluate":
            time.sleep(1.5)
        result = {"structuredContent": {"ok": True, "tool": value["params"]["name"]}}
    else:
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": value["id"], "result": result}), flush=True)
"#;
    let mcp = std::sync::Arc::new(PersistentStdioBrowserMcp::new(
        vec!["python3".into(), "-c".into(), source.into()],
        "test-client".into(),
    ));
    let slow = {
        let mcp = mcp.clone();
        std::thread::spawn(move || mcp.call("browser_evaluate", json!({})).unwrap())
    };
    std::thread::sleep(Duration::from_millis(500));
    let started = Instant::now();
    let listing = mcp.call("browser_tabs", json!({"action": "list"})).unwrap();
    assert_eq!(listing["tool"], "browser_tabs");
    assert!(started.elapsed() < Duration::from_millis(900), "the listing waited {:?}", started.elapsed());
    assert_eq!(slow.join().unwrap()["tool"], "browser_evaluate");
}

#[test]
fn raw_stdio_byte_peak_includes_ignored_frames_and_exact_utf8_bytes() {
    let (send, receive) = mpsc::channel();
    let larger = r#"{ "id": 1, "result": { "text": "данные" } }"#;
    let answer = r#"{"id":2,"result":{"ok":true}}"#;
    send.send(ReceivedFrame::decode(larger).unwrap()).unwrap();
    send.send(ReceivedFrame::decode(answer).unwrap()).unwrap();
    let mut peak = None;
    let received = receive_response(&receive, 2, Instant::now() + Duration::from_secs(1), &mut peak).unwrap();
    assert_eq!(received["result"]["ok"], true);
    assert_eq!(peak, Some(larger.len()));
}
