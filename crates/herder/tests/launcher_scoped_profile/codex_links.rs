use super::*;

#[test]
fn duplicate_codex_links_are_ambiguous_over_stdio() {
    use std::io::{BufRead, BufReader, Write};
    let f = Fixture::new();
    f.migrate_v4();
    let first = codex_fixture_profile(&f, "fake-thread");
    let mut second = first.clone();
    second["owner"]["instance"] = serde_json::json!("codex-test-two");
    let profile_two = f.root.join("profile-two.json");
    fs::write(&f.profile, first.to_string()).unwrap();
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&profile_two)
        .unwrap()
        .write_all(second.to_string().as_bytes())
        .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .arg("--trusted-owner-profile")
        .arg(&f.profile)
        .arg("--trusted-owner-profile")
        .arg(&profile_two)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let call = |input: &mut std::process::ChildStdin,
                out: &mut BufReader<std::process::ChildStdout>,
                value: serde_json::Value| {
        writeln!(input, "{value}").unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        serde_json::from_str::<serde_json::Value>(&line).unwrap()
    };
    let meta = serde_json::json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}},"io.modelcontextprotocol/clientInfo":{"name":"owner-test","version":"1"}});
    for (id, instance) in [(1, "codex-test"), (2, "codex-test-two")] {
        let created = call(
            &mut input,
            &mut out,
            serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"_meta":meta,"name":"session_create","arguments":{"instance_ref":instance,"prompt":"fixture","request_key":instance}}}),
        );
        assert_eq!(created["result"]["resultType"], "task", "{created}");
    }
    fs::create_dir_all(f.root.join("sessions")).unwrap();
    fs::write(
        f.root.join("sessions/fixture.jsonl"),
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"fake-thread\"}}\n",
    )
    .unwrap();
    let searched = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":30,"method":"tools/call","params":{"_meta":meta,"name":"search_sessions","arguments":{"query":"ake-th"}}}),
    );
    assert_eq!(
        searched["result"]["structuredContent"]["total_hits"], 2,
        "{searched}"
    );
    let result = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"_meta":meta,"name":"session_messages","arguments":{"session_ref":"codex:fake-thread"}}}),
    );
    assert_eq!(
        result["result"]["structuredContent"]["code"], "ambiguous_native_identity",
        "{result}"
    );
    drop(input);
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn codex_session_links_read_and_export_over_stdio() {
    use std::io::{BufRead, BufReader, Write};
    let f = Fixture::new();
    f.migrate_v4();
    fs::write(
        &f.profile,
        codex_fixture_profile(&f, "fake-thread").to_string(),
    )
    .unwrap();
    fs::create_dir_all(f.root.join("sessions")).unwrap();
    let rollout = "{\"type\":\"session_meta\",\"payload\":{\"id\":\"fake-thread\"}}\n";
    fs::write(f.root.join("sessions/fixture.jsonl"), rollout).unwrap();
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
                value: serde_json::Value| {
        writeln!(input, "{value}").unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        serde_json::from_str::<serde_json::Value>(&line).unwrap()
    };
    let meta = serde_json::json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}},"io.modelcontextprotocol/clientInfo":{"name":"owner-test","version":"1"}});
    let created = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"_meta":meta,"name":"session_create","arguments":{"instance_ref":"codex-test","prompt":"unique test prompt","request_key":"link-fixture"}}}),
    );
    assert_eq!(created["result"]["resultType"], "task", "{created}");
    assert!(f.root.join("sent").exists(), "{created}");
    let linked = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"_meta":meta,"name":"session_messages","arguments":{"session_ref":"https://agent.bezrabotnyi.com/#/session/codex%3Afake-thread"}}}),
    );
    assert_eq!(
        linked["result"]["structuredContent"]["page"]["messages"][0]["text"], "unique test prompt",
        "{linked}"
    );
    fs::write(f.root.join("large-history"), "").unwrap();
    let first = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"_meta":meta,"name":"session_messages","arguments":{"session_ref":"codex:fake-thread"}}}),
    );
    let first_page = &first["result"]["structuredContent"]["page"];
    assert_eq!(
        first_page["messages"].as_array().unwrap().len(),
        100,
        "{first}"
    );
    let cursor = first_page["next_cursor"].as_str().expect("snapshot cursor");
    assert_ne!(
        cursor, "native-page-2",
        "native cursor must not escape unbound"
    );
    let next_request = |id, cursor: &str| serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"_meta":meta,"name":"session_messages","arguments":{"session_ref":"codex:fake-thread","cursor":cursor}}});
    let second = call(&mut input, &mut out, next_request(22, cursor));
    assert_eq!(
        second["result"]["structuredContent"]["page"]["messages"][0]["text"], "stable-100",
        "{second}"
    );
    fs::write(f.root.join("history-changed"), "").unwrap();
    let changed = call(&mut input, &mut out, next_request(23, cursor));
    assert_eq!(
        changed["result"]["structuredContent"]["code"], "unsupported_cursor",
        "{changed}"
    );
    fs::remove_file(f.root.join("large-history")).unwrap();
    let exported = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"_meta":meta,"name":"session_export","arguments":{"session_ref":"codex://threads/fake-thread?hostId=local","format":"native"}}}),
    );
    let path = exported["result"]["structuredContent"]["handle"]["path"]
        .as_str()
        .unwrap_or_else(|| panic!("{exported}"));
    assert_eq!(fs::read_to_string(path).unwrap(), rollout);
    let searched = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":30,"method":"tools/call","params":{"_meta":meta,"name":"search_sessions","arguments":{"query":"ake-th"}}}),
    );
    assert_eq!(
        searched["result"]["structuredContent"]["total_hits"], 1,
        "{searched}"
    );
    let foreign = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"_meta":meta,"name":"session_export","arguments":{"session_ref":"codex://threads/fake-thread?hostId=wrong","format":"native"}}}),
    );
    assert_eq!(
        foreign["result"]["structuredContent"]["code"], "unauthorized",
        "{foreign}"
    );
    let cursor = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"_meta":meta,"name":"session_messages","arguments":{"session_ref":"codex:fake-thread","cursor":"another-page"}}}),
    );
    assert_eq!(
        cursor["result"]["structuredContent"]["code"], "unsupported_cursor",
        "{cursor}"
    );
    fs::remove_file(f.root.join("sessions/fixture.jsonl")).unwrap();
    fs::write(f.root.join("outside.jsonl"), rollout).unwrap();
    std::os::unix::fs::symlink(
        f.root.join("outside.jsonl"),
        f.root.join("sessions/fixture.jsonl"),
    )
    .unwrap();
    let escaped = call(
        &mut input,
        &mut out,
        serde_json::json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"_meta":meta,"name":"session_export","arguments":{"session_ref":"codex:fake-thread","format":"native"}}}),
    );
    assert_eq!(
        escaped["result"]["structuredContent"]["code"], "rollout_unavailable",
        "{escaped}"
    );
    drop(input);
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn native_codex_startup_failure_keeps_core_available() {
    use std::io::Write;

    let f = Fixture::new();
    let profile = codex_fixture_profile(&f, "fake-thread");
    let fake = PathBuf::from(
        profile["owner"]["ahap_env"]["AHAP_CODEX_BIN"]
            .as_str()
            .unwrap(),
    );
    fs::write(
        &fake,
        r#"#!/usr/bin/python3
import json,sys
for line in sys.stdin:
 r=json.loads(line)
 if r.get('method') == 'initialize':
  print(json.dumps({'id':r['id'],'error':{'code':-32000,'message':'native remote startup failure'}}),flush=True)
"#,
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(&f.profile, profile.to_string()).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .arg("--trusted-owner-profile")
        .arg(&f.profile)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let request = serde_json::json!({
        "jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{
            "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"native-startup-test","version":"1"}},
            "name":"discover_instances","arguments":{}
        }
    });
    writeln!(input, "{request}").unwrap();
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let response: serde_json::Value = serde_json::from_slice(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .next()
            .unwrap()
            .as_bytes(),
    )
    .unwrap();
    assert!(
        response["result"]["structuredContent"]["instances"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("native remote startup failure")
    );
}

#[test]
fn native_codex_owner_recovers_the_same_thread_once_after_restart() {
    exercise_codex_owner_recovery(CodexHandoff::Cohort);
}

#[test]
fn native_codex_owner_discovers_new_chats_after_restart() {
    exercise_codex_owner_recovery(CodexHandoff::Instance);
}

#[test]
fn native_codex_workspace_handoff_matches_legacy_wait_status_and_recovery() {
    exercise_codex_owner_recovery(CodexHandoff::Workspaces);
}

#[test]
fn native_codex_workspace_handoff_discovers_chats_without_an_exact_cohort() {
    exercise_codex_owner_recovery(CodexHandoff::WorkspacesOnly);
}

#[test]
fn trusted_profile_accepts_workspace_handoff_only_for_codex() {
    use serde_json::json;
    let f = Fixture::new();
    let mut profile = json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{
        "principal":"owner","node":"local","instance":"local-opencode","kind":"opencode",
        "executable":fs::canonicalize("/usr/bin/python3").unwrap(),"code_home":f.root,"cwd":f.root,
        "ahap_base_url":"http://127.0.0.1:1",
        "opencode_recovery":{"autopilot_state_dir":f.root,"legacy_handoff":{
            "native_sessions":["existing"], "activation_file":f.root.join("activation"),
            "human_stops":f.root.join("stops"),"unfinished_sessions":f.root.join("unfinished"),
            "human_requests":f.root.join("requests"),"choices":f.root.join("choices")}}
    }});
    fs::write(&f.profile, profile.to_string()).unwrap();
    assert!(scoped_profile::open_owner(&f.profile).is_ok());
    profile["owner"]["opencode_recovery"]["legacy_handoff"]["workspaces"] =
        json!([{"cwd":"/work/one","provider":"opencodex"}]);
    fs::write(&f.profile, profile.to_string()).unwrap();
    assert!(scoped_profile::open_owner(&f.profile).is_err());
}
