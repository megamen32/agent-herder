use super::*;

#[test]
fn trusted_owner_launcher_wires_create_and_scoped_read_over_stdio() {
    use std::io::{BufRead, BufReader, Write};
    let f = Fixture::new();
    let p = codex_fixture_profile(&f, "fake-thread");
    fs::write(&f.profile, p.to_string()).unwrap();
    if let Some(probe) = std::env::var_os("HERDER_OWNER_SDK_PROBE") {
        let result = Command::new(probe)
            .arg("--preflight")
            .arg(env!("CARGO_BIN_EXE_herder_native_stdio"))
            .arg(&f.profile)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "SDK preflight: {} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("self=unknown no_effect=true"));
    }
    if let Some(probe) = std::env::var_os("HERDER_OWNER_SDK_FULL") {
        let result = Command::new(probe)
            .arg(env!("CARGO_BIN_EXE_herder_native_stdio"))
            .arg(&f.profile)
            .arg("codex-test")
            .arg("unique test prompt")
            .arg(f.root.join("sdk-receipt.jsonl"))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "SDK owner flow: {} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("\"task_reopen\":\"terminal\""));
        return;
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .arg("--trusted-owner-profile")
        .arg(&f.profile)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let call = |input: &mut std::process::ChildStdin,
                out: &mut BufReader<std::process::ChildStdout>,
                v: serde_json::Value| {
        writeln!(input, "{v}").unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        serde_json::from_str::<serde_json::Value>(&line).unwrap()
    };
    let meta = serde_json::json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}},"io.modelcontextprotocol/clientInfo":{"name":"owner-test","version":"1"},"principal":"spoof"});
    let created = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"_meta":meta,"name":"session_create","arguments":{"instance_ref":"codex-test","prompt":"unique test prompt","request_key":"one"}}}),
    );
    assert_eq!(
        created["result"]["resultType"],
        "task",
        "{created}; native trace: {}",
        fs::read_to_string(f.root.join("native-trace")).unwrap_or_default()
    );
    assert!(
        f.root.join("sent").exists(),
        "prompt must pass through actual bounded fake port: {created}"
    );
    let task_id = created["result"]["taskId"].as_str().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    let terminal = loop {
        let terminal = call(
            &mut input,
            &mut out,
            serde_json::json!({"jsonrpc":"2.0","id":8,"method":"tasks/get","params":{"_meta":meta,"taskId":task_id}}),
        );
        match terminal["result"]["status"].as_str() {
            Some("completed") => break terminal,
            Some("working") if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => panic!(
                "{terminal}; native trace: {}",
                fs::read_to_string(f.root.join("native-trace")).unwrap_or_default()
            ),
        }
    };
    assert_eq!(terminal["result"]["status"], "completed", "{terminal}");
    assert_eq!(
        terminal["result"]["result"]["structuredContent"]["prompt"]["outcome"], "confirmed",
        "{terminal}"
    );
    let db = Connection::open(&f.db).unwrap();
    let session: String = db
        .query_row("SELECT session_ref FROM session_bindings", [], |r| r.get(0))
        .unwrap();
    let metadata_inventory = serde_json::json!({"jsonrpc":"2.0","id":91,"method":"tools/call","params":{"_meta":meta,"name":"session_inventory","arguments":{"node_ref":"local","instance_ref":"codex-test","limit":1}}});
    let off = call(&mut input, &mut out, metadata_inventory.clone());
    assert_eq!(
        off["result"]["structuredContent"]["code"], "metadata_inventory_not_enabled",
        "{off}"
    );
    let registered = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":92,"method":"tools/call","params":{"_meta":meta,"name":"session_list","arguments":{"node_ref":"local","instance_ref":"codex-test"}}}),
    );
    assert_eq!(
        registered["result"]["structuredContent"]["sessions"][0]["session_ref"], session,
        "{registered}"
    );
    assert_eq!(
        registered["result"]["structuredContent"]["scope"],
        "authorized_registered_sessions"
    );
    let response = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"_meta":meta,"name":"session_messages","arguments":{"session_ref":session}}}),
    );
    assert_eq!(
        response["result"]["structuredContent"]["page"]["messages"][0]["text"],
        "unique test prompt",
        "{response}"
    );
    let archived = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":93,"method":"tools/call","params":{"_meta":meta,"name":"session_archive","arguments":{"session_ref":session,"request_key":"archive-fixture"}}}),
    );
    assert_eq!(
        archived["result"]["structuredContent"]["archived"], true,
        "{archived}"
    );
    let repeat = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":94,"method":"tools/call","params":{"_meta":meta,"name":"session_archive","arguments":{"session_ref":session,"request_key":"archive-fixture"}}}),
    );
    assert_eq!(
        repeat["result"]["structuredContent"],
        archived["result"]["structuredContent"]
    );
    let list_args = serde_json::json!({"node_ref":"local","instance_ref":"codex-test"});
    let listed = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":95,"method":"tools/call","params":{"_meta":meta,"name":"session_list","arguments":list_args}}),
    );
    assert_eq!(
        listed["result"]["structuredContent"]["sessions"],
        serde_json::json!([]),
        "{listed}"
    );
    let listed = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":96,"method":"tools/call","params":{"_meta":meta,"name":"session_list","arguments":{"node_ref":"local","instance_ref":"codex-test","archived":true}}}),
    );
    assert_eq!(
        listed["result"]["structuredContent"]["sessions"][0]["session_ref"], session,
        "{listed}"
    );
    let restored = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":97,"method":"tools/call","params":{"_meta":meta,"name":"session_unarchive","arguments":{"session_ref":session,"request_key":"unarchive-fixture"}}}),
    );
    assert_eq!(
        restored["result"]["structuredContent"]["archived"], false,
        "{restored}"
    );
    fs::remove_file(f.root.join("state_5.sqlite")).unwrap();
    let resolved = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"_meta":meta,"name":"session_resolve","arguments":{"harness":"codex","native_session_id":"fake-thread","node_ref":"local"}}}),
    );
    assert_eq!(
        resolved["result"]["structuredContent"]["session_ref"], session,
        "{resolved}"
    );
    let instances = call(
        &mut input,
        &mut out,
        serde_json::json!({
            "jsonrpc":"2.0","id":20,"method":"tools/call","params":{"_meta":meta,
                "name":"discover_instances","arguments":{"node_ref":"local"}}
        }),
    );
    let instance = &instances["result"]["structuredContent"]["instances"][0];
    assert_eq!(instance["instance_ref"], "codex-test", "{instances}");
    assert_eq!(instance["harness"], "codex");
    // The web UI shows its picture button from these flags.
    assert_eq!(instance["capabilities"]["controlCapabilities"], serde_json::json!({"imageInput":true,"fileInput":false}));
    let mut ordinary = meta.clone();
    ordinary["io.modelcontextprotocol/clientCapabilities"] = serde_json::json!({});
    let sender =
        serde_json::json!({"hostId":"remote","harness":"opencode","nativeSessionId":"sender"});
    let delivery = serde_json::json!({"_meta":ordinary,"name":"deliver_envelope","arguments":{
        "target":{"hostId":"local","harness":"codex","nativeSessionId":"fake-thread"},
        "sender":sender,"inputId":"cross-host-followup","message":"Follow-up from OpenCode"
    }});
    for id in [21, 22] {
        let delivered = call(
            &mut input,
            &mut out,
            serde_json::json!({
                "jsonrpc":"2.0","id":id,"method":"tools/call","params":delivery
            }),
        );
        assert_eq!(
            delivered["result"]["structuredContent"]["outcome"], "confirmed",
            "{delivered}"
        );
    }
    let receipt = call(
        &mut input,
        &mut out,
        serde_json::json!({
            "jsonrpc":"2.0","id":23,"method":"tools/call","params":{"_meta":ordinary,
                "name":"deliver_receipt","arguments":{"session_ref":session,"request_key":"cross-host-followup"}}
        }),
    );
    assert_eq!(
        receipt["result"]["structuredContent"]["native_receipt"]["sender"], sender,
        "{receipt}"
    );
    let trace = fs::read_to_string(f.root.join("native-trace")).unwrap();
    assert_eq!(
        trace
            .lines()
            .filter(|method| *method == "turn/start")
            .count(),
        2,
        "{trace}"
    );
    let timer_request = serde_json::json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"_meta":meta,"name":"automation_create","arguments":{"session_ref":session,"request_key":"owner-stdio-timer","rule":{"kind":"timer","trigger":{"kind":"delay","delay_ms":3600000},"wake_message":"resume after timer"}}}});
    let timer = call(&mut input, &mut out, timer_request.clone());
    let timer = timer["result"]["structuredContent"].clone();
    assert_eq!(timer["status"], "armed", "{timer}");
    let rule_ref = timer["rule_ref"].as_str().unwrap().to_owned();
    let pending = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"_meta":meta,"name":"automation_wait_status","arguments":{"harness":"codex","native_session_id":"fake-thread","node_ref":"local"}}}),
    );
    assert_eq!(
        pending["result"]["structuredContent"]["blocked"], true,
        "{pending}"
    );
    drop(input);
    let _ = child.wait();
    // A fresh launcher must derive the same exact grant from the durable receipt.
    let mut inventory_profile = p.clone();
    inventory_profile["owner"]["codex_metadata_inventory"] = serde_json::json!(true);
    fs::write(&f.profile, inventory_profile.to_string()).unwrap();
    let state = Connection::open(f.root.join("state_5.sqlite")).unwrap();
    state.execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY, archived INTEGER, cwd TEXT, updated_at INTEGER);
        INSERT INTO threads VALUES ('unregistered', 0, '/project', 10);").unwrap();
    drop(state);
    let mut reopened = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .arg("--trusted-owner-profile")
        .arg(&f.profile)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = reopened.stdin.take().unwrap();
    let mut out = BufReader::new(reopened.stdout.take().unwrap());
    let inventory = call(&mut input, &mut out, metadata_inventory.clone());
    let data = &inventory["result"]["structuredContent"];
    assert_eq!(
        data["sessions"][0]["native_session_id"], "unregistered",
        "{inventory}"
    );
    assert!(data["sessions"][0].get("session_ref").is_none());
    assert_eq!(
        data["runtime"]["complete"], false,
        "a private stdio child cannot assert shared controller coverage"
    );
    let mut wrong_node = metadata_inventory;
    wrong_node["params"]["arguments"]["node_ref"] = serde_json::json!("other");
    let denied_inventory = call(&mut input, &mut out, wrong_node);
    assert_eq!(
        denied_inventory["result"]["structuredContent"]["code"],
        "owner_profile_mismatch"
    );
    let bound: i64 = db
        .query_row("SELECT COUNT(*) FROM session_bindings", [], |r| r.get(0))
        .unwrap();
    assert_eq!(bound, 1, "listing metadata must not bind unregistered IDs");
    let after = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"_meta":meta,"name":"session_messages","arguments":{"session_ref":session}}}),
    );
    assert_eq!(
        after["result"]["structuredContent"]["page"]["messages"][0]["text"], "unique test prompt",
        "{after}"
    );
    let restored = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"_meta":meta,"name":"automation_get","arguments":{"rule_ref":rule_ref}}}),
    );
    assert_eq!(restored["result"]["structuredContent"], timer, "{restored}");
    let retry = call(&mut input, &mut out, timer_request);
    assert_eq!(retry["result"]["structuredContent"], timer, "{retry}");
    let cancelled = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"_meta":meta,"name":"automation_delete","arguments":{"rule_ref":rule_ref,"revision":timer["revision"]}}}),
    );
    assert_eq!(
        cancelled["result"]["structuredContent"]["status"], "cancelled",
        "{cancelled}"
    );
    let settled = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"_meta":meta,"name":"automation_wait_status","arguments":{"harness":"codex","native_session_id":"fake-thread","node_ref":"local"}}}),
    );
    assert_eq!(
        settled["result"]["structuredContent"]["blocked"], false,
        "{settled}"
    );
    let imported = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"_meta":meta,"name":"session_messages","arguments":{"session_ref":"imported"}}}),
    );
    assert_eq!(imported["result"]["isError"], true, "{imported}");
    drop(input);
    let _ = reopened.wait();
    // Selecting another trusted principal does not inherit the old owner's grant.
    let mut other_profile = p.clone();
    other_profile["owner"]["principal"] = serde_json::json!("other-owner");
    fs::write(&f.profile, other_profile.to_string()).unwrap();
    let mut other = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .arg("--trusted-owner-profile")
        .arg(&f.profile)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = other.stdin.take().unwrap();
    let mut out = BufReader::new(other.stdout.take().unwrap());
    let denied = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"_meta":meta,"name":"session_messages","arguments":{"session_ref":session}}}),
    );
    assert_eq!(denied["result"]["isError"], true, "{denied}");
    drop(input);
    let _ = other.wait();
}

#[test]
fn trusted_codex_owner_steers_only_the_exact_active_turn() {
    use serde_json::json;
    let f = Fixture::new();
    let profile = codex_fixture_profile(&f, "fake-thread");
    fs::write(&f.profile, profile.to_string()).unwrap();
    let mut owner = FixtureChild(launch_recovery_owner(&f));
    let mut meta = recovery_client_meta();
    meta["io.modelcontextprotocol/clientCapabilities"] =
        json!({"extensions":{"io.modelcontextprotocol/tasks":{}}});
    let created = opencode_fixture_rpc(
        &mut owner.0,
        "tools/call",
        json!({
            "_meta":meta, "name":"session_create", "arguments":{
                "instance_ref":"codex-test", "prompt":"First turn", "request_key":"create-for-steering"
            }
        }),
    );
    assert_eq!(created["resultType"], "task", "{created}");
    assert!(f.root.join("sent").exists(), "{created}");
    let session: String = Connection::open(&f.db)
        .unwrap()
        .query_row("SELECT session_ref FROM session_bindings", [], |row| {
            row.get(0)
        })
        .unwrap();
    fs::write(f.root.join("active-fixture"), "").unwrap();
    let mut steer = |key, turn| {
        call_opencode_fixture(
            &mut owner.0,
            "deliver_message",
            json!({
                "session_ref":session,"message":"Fixture idle probe","request_key":key,
                "mode":"current","expected_turn":turn
            }),
        )
    };
    assert_eq!(steer("stale-steer-fixture", "stale-turn")["effect"], "none");
    assert!(!f.root.join("steered").exists());
    let steered = steer("exact-steer-fixture", "active-turn");
    assert!(f.root.join("steered").exists(), "{steered}");
    let receipt = call_opencode_fixture(
        &mut owner.0,
        "deliver_receipt",
        json!({
            "session_ref":session,"request_key":"exact-steer-fixture"
        }),
    );
    assert_eq!(
        receipt["native_receipt"]["native_id"], "active-turn",
        "{receipt}"
    );
}
