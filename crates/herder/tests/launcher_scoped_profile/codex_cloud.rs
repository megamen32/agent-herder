use super::*;

#[test]
#[ignore = "requires a disposable persisted real Codex thread"]
fn real_codex_owner_archive_and_filtered_readback() {
    use std::io::{BufRead, BufReader, Write};
    let home = PathBuf::from(std::env::var_os("HERDER_ARCHIVE_QA_HOME").unwrap());
    let native = std::env::var("HERDER_ARCHIVE_QA_THREAD").unwrap();
    let f = Fixture::new();
    f.migrate_v4();
    let executable = fs::canonicalize("/home/roomhacker/.opencodex/bin/codex").unwrap();
    fs::write(
        &f.profile,
        serde_json::json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{
            "kind":"codex","principal":"archive-qa","node":"local","instance":"codex-qa",
            "executable":executable,"code_home":home,"cwd":home
        }})
        .to_string(),
    )
    .unwrap();
    let binary = std::env::var_os("HERDER_V1_CANDIDATE_BINARY")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_herder_native_stdio").into());
    let mut child = Command::new(binary)
        .arg("--trusted-owner-profile")
        .arg(&f.profile)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let meta = serde_json::json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}});
    let mut call = |id, name, args: serde_json::Value| {
        writeln!(input,"{}",serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"_meta":meta,"name":name,"arguments":args}})).unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        println!("QA {id} {value}");
        assert_eq!(value["result"]["isError"], false, "{value}");
        value["result"]["structuredContent"].clone()
    };
    let registered = call(
        1,
        "session_register",
        serde_json::json!({"instance_ref":"codex-qa","native_session_id":native,"request_key":"archive-qa-register"}),
    );
    let session = registered["session_ref"].as_str().unwrap();
    let before = call(
        2,
        "session_list",
        serde_json::json!({"node_ref":"local","instance_ref":"codex-qa","scope":"all"}),
    );
    assert!(
        before["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["session_ref"] == session)
    );
    let archive = call(
        3,
        "session_archive",
        serde_json::json!({"session_ref":session,"request_key":"archive-qa-once"}),
    );
    assert_eq!(archive["archived"], true);
    let again = call(
        4,
        "session_archive",
        serde_json::json!({"session_ref":session,"request_key":"archive-qa-once"}),
    );
    assert_eq!(again, archive);
    let after = call(
        5,
        "session_list",
        serde_json::json!({"node_ref":"local","instance_ref":"codex-qa","scope":"all"}),
    );
    assert!(
        !after["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["session_ref"] == session)
    );
    let archived = call(
        6,
        "session_list",
        serde_json::json!({"node_ref":"local","instance_ref":"codex-qa","scope":"all","archived":true}),
    );
    assert!(
        archived["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["session_ref"] == session && row["archived"] == true)
    );
    drop(input);
    assert!(child.wait().unwrap().success());
}

#[test]
fn codex_cloud_mcp_callback_survives_restart() {
    use serde_json::{Value, json};
    use std::{
        io::{BufRead, BufReader, Write},
        time::{Duration, Instant},
    };

    let fixture = codex_cloud_owner_fixture();
    let config_home = fixture.root.join("config");
    let config_dir = config_home.join("agent-herder");
    let second_home = fixture.root.join("account2");
    let registry = config_dir.join("codex-cloud-accounts.json");
    fs::create_dir_all(config_dir).unwrap();
    fs::create_dir(&second_home).unwrap();
    fs::write(
        &registry,
        json!([{"name":"account2","codexHome":second_home}]).to_string(),
    )
    .unwrap();

    let codex = fixture.root.join("fake-codex");
    let claude = fixture.root.join("fake-claude");
    for (path, script) in [
        (
            &codex,
            r#"#!/bin/sh
[ "$1" = cloud ] || exit 81
case "${CODEX_HOME##*/}" in
  .codex) account=default; count=3; id=aaaaaaaa ;;
  account2) account=account2; count=2; id=bbbbbbbb ;;
  *) exit 82 ;;
esac
if [ "$#" = 1 ]; then
  printf 'auth: mode=ChatGPT account_id=%s-fixture-private-tail\n' "$id" > error.log
  if [ "${GIT_CONFIG_COUNT:-0}" = 1 ]; then
    [ "$GIT_CONFIG_VALUE_0" = https://github.com/owner/project ] || exit 86
    if [ "$account" = default ] && [ -f "$CLOUD_FIXTURE/default-unknown" ]; then
      exit 1
    fi
    printf 'env: by-repo returned 1 env(s) for owner/project\nenv.select: autodetected id=env_%s label=Project\n' "$account" >> error.log
  fi
  printf 'env_tui: global list -> %d envs\n' "$count" >&2
  exit 0
fi
cd "$CLOUD_FIXTURE" || exit 82
case "$2" in
  exec)
    { [ "$3" = "--env=env_$account" ] || { [ "$account" = default ] && [ "$3" = "--env=owner/project" ]; }; } &&
      [ "$4" = --branch=main ] &&
      [ "$5" = --attempts=2 ] && [ "$6" = -- ] && [ "$7" = "Tiny test" ] || exit 83
    echo "$account" >> submissions
    if [ "$account" = default ]; then
      if [ -f unconfirmed ]; then
        printf 'connection closed\n' >&2
      else
        printf 'Error: 429 Too Many Requests\n' >&2
      fi
      exit 1
    fi
    printf 'https://chatgpt.com/codex/tasks/task_fixture\n' ;;
  status)
    [ "$3" = task_fixture ] && [ "$account" = account2 ] || exit 84
    echo poll >> polls
    if [ -f terminal ]; then
      printf '[READY] Tiny test\nfixture • just now • +1/-0 • 1 file\n'
    else
      printf 'simulated network error\n' >&2
      exit 1
    fi ;;
  diff)
    [ "$3" = task_fixture ] && [ "$account" = account2 ] || exit 87
    printf 'diff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n@@ -1 +1,2 @@\n base\n+hello\n' ;;
  *) exit 85 ;;
esac
"#,
        ),
        (
            &claude,
            r#"#!/bin/sh
[ "$1" = -p ] && [ "$2" = --cloud ] && [ "$3" = session_fixture ] || exit 91
printf '%s\n' "$6" >> "$CLOUD_FIXTURE/callbacks"
printf '{"ok":true,"session_id":"session_fixture"}\n'
"#,
        ),
    ] {
        fs::write(path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let start = || {
        Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
            .arg("--trusted-owner-profile")
            .arg(&fixture.profile)
            .env("HOME", &fixture.root)
            .env("XDG_CONFIG_HOME", &config_home)
            .env("HERDER_CODEX_CLOUD_CLI", &codex)
            .env("HERDER_CLAUDE_WEB_CLI", &claude)
            .env("HERDER_CLAUDE_WEB_CONFIG_DIR", &fixture.root)
            .env("CLOUD_FIXTURE", &fixture.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let mut child = start();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut send = |id, method, params: Value| {
        let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        writeln!(child.stdin.as_mut().unwrap(), "{request}").unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()
    };
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "io.modelcontextprotocol/clientCapabilities":{}});
    let listing = send(1, "tools/list", json!({"_meta":meta}));
    assert!(
        listing["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "session_create_cloud"),
        "{listing}"
    );
    let listed = send(
        2,
        "tools/call",
        json!({
            "_meta":meta, "name":"account_list", "arguments":{}
        }),
    );
    assert_eq!(
        listed["result"]["structuredContent"]["accounts"],
        json!([
            {"name":"default","accountIdPrefix":"aaaaaaaa","environmentCount":3},
            {"name":"account2","accountIdPrefix":"bbbbbbbb","environmentCount":2}
        ]),
        "{listed}"
    );
    let launch_args = json!({
        "repo":"https://github.com/owner/project.git", "branch":"main", "attempts":2,
        "prompt":"Tiny test", "name":"cloud test",
        "sender":{"hostId":"claude-web","harness":"claude","nativeSessionId":"session_fixture"}
    });
    let mut launch = |id, arguments| {
        send(
            id,
            "tools/call",
            json!({
                "_meta":meta, "name":"session_create_cloud", "arguments":arguments
            }),
        )
    };
    let mut explicit = launch_args.clone();
    explicit["account"] = json!("default");
    let unknown_marker = fixture.root.join("default-unknown");
    fs::write(&unknown_marker, "").unwrap();
    let rejected = launch(3, explicit);
    fs::remove_file(unknown_marker).unwrap();
    assert_eq!(
        rejected["result"]["structuredContent"]["code"], "cloud_account_quota_exhausted",
        "{rejected}"
    );

    fs::write(fixture.root.join("unconfirmed"), "").unwrap();
    let unknown = launch(4, launch_args.clone());
    assert_eq!(
        unknown["result"]["structuredContent"]["effect"], "unknown",
        "{unknown}"
    );
    fs::remove_file(fixture.root.join("unconfirmed")).unwrap();
    assert_eq!(
        fs::read_to_string(fixture.root.join("submissions")).unwrap(),
        "default\ndefault\n"
    );

    let launched = launch(5, launch_args);
    assert_eq!(
        launched["result"]["structuredContent"]["taskId"], "task_fixture",
        "{launched}"
    );
    assert_eq!(
        launched["result"]["structuredContent"]["account"], "account2",
        "{launched}"
    );
    assert_eq!(
        fs::read_to_string(fixture.root.join("submissions")).unwrap(),
        "default\ndefault\ndefault\naccount2\n"
    );
    let job = || {
        let raw = Writer::open_file(&fixture.db)
            .unwrap()
            .get_setting("codex-cloud-v1", "task_fixture")
            .unwrap()
            .unwrap();
        serde_json::from_str::<Value>(&raw).unwrap()
    };
    let wait = |condition: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(12);
        while !condition() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(condition());
    };
    let callbacks = fixture.root.join("callbacks");
    wait(&|| job()["delay"] == 2_000);
    assert_eq!(job()["status"], "pending");
    assert!(!callbacks.exists());
    child.kill().unwrap();
    child.wait().unwrap();

    assert_eq!(job()["account"], "account2");
    fs::remove_file(registry).unwrap();
    fs::write(fixture.root.join("terminal"), "").unwrap();
    let mut child = start();
    wait(&|| job()["delivered"] == true);
    assert_eq!(job()["status"], "completed");
    child.kill().unwrap();
    child.wait().unwrap();

    let mut child = start();
    std::thread::sleep(Duration::from_millis(2400));
    child.kill().unwrap();
    child.wait().unwrap();
    let message = fs::read_to_string(callbacks).unwrap();
    assert_eq!(
        message,
        concat!(
            "[herder callback] Codex cloud test (task_fixture) outcome=completed: finished: Tiny test\n",
            "Task: https://chatgpt.com/codex/tasks/task_fixture\n",
            "Account: account2\n",
            "Diff: 1 file(s), +1/-0\n",
        )
    );
    assert_eq!(
        fs::read_to_string(fixture.root.join("polls")).unwrap(),
        "poll\npoll\n"
    );
    let outbox = Writer::open_file(&fixture.db)
        .unwrap()
        .list_settings("completion-outbox-v1", "")
        .unwrap();
    assert_eq!(outbox.len(), 1);
    let receipt: Value = serde_json::from_str(&outbox[0].1).unwrap();
    assert_eq!(receipt["finished"], true);
    assert_eq!(receipt["receipt"]["session_id"], "session_fixture");
}

fn codex_cloud_owner_fixture() -> Fixture {
    let fixture = Fixture::new();
    fixture.migrate_v4();
    fs::write(&fixture.profile, serde_json::json!({
        "database":fixture.db, "gate":fixture.gate, "generation":"generation",
        "owner":{
            "kind":"hermes", "principal":"cloud-fixture", "node":"local", "instance":"cloud-fixture",
            "executable":fs::canonicalize("/usr/bin/true").unwrap(), "ahap_args":[],
            "code_home":fixture.root, "cwd":fixture.root
        }
    }).to_string()).unwrap();

    fixture
}

#[test]
#[ignore = "read-only check against the host's actual Codex Cloud accounts"]
fn codex_cloud_live_account_inventory() {
    use serde_json::{Value, json};
    use std::io::Write;

    let fixture = codex_cloud_owner_fixture();
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .arg("--trusted-owner-profile")
        .arg(&fixture.profile)
        .env_remove("HERDER_CODEX_CLOUD_CLI")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let request = json!({
        "jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{
            "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
                "io.modelcontextprotocol/clientCapabilities":{}},
            "name":"list_codex_cloud_accounts", "arguments":{}
        }
    });
    // The stdin pipe must remain open until the MCP call has completed.
    writeln!(child.stdin.as_mut().unwrap(), "{request}").unwrap();
    let mut line = String::new();
    use std::io::BufRead;
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    let response: Value = serde_json::from_str(&line).unwrap();
    let accounts = response["result"]["structuredContent"]["accounts"]
        .as_array()
        .expect("account inventory");
    assert!(!accounts.is_empty());
    for account in accounts {
        println!(
            "{} id={} environments={}",
            account["name"], account["accountIdPrefix"], account["environmentCount"]
        );
    }
}
