use serde_json::{Value, json};
#[path = "../src/bin/herder_native_stdio/test_support.rs"]
mod test_support;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

#[test]
fn claude_sdk_lifecycle_rejects_cli_handshake() {
    let output = Command::new(env!("CARGO_BIN_EXE_herder_claude_ahap"))
        .env_clear()
        .env("ENABLE_CLAUDE_SDK", "true")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Claude SDK requires"));
}

#[test]
fn owned_cli_over_stdio() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let dir = root.join("projects/work");
    fs::create_dir_all(&dir).unwrap();
    let row = json!({"cwd":root,"type":"user","message":{"content":"hello"}});
    fs::write(dir.join("local.jsonl"), row.to_string()).unwrap();
    let src = root.join("cli.rs");
    let cli = root.join("cli");
    fs::write(
        &src,
        r#"fn main(){
        let args:Vec<_> = std::env::args().skip(1).collect();
        if args == ["--version"] { return; }
        assert_eq!(args,["-p","wait","--resume","local","--output-format","json"]);
        loop { std::thread::park() }
    }"#,
    )
    .unwrap();
    assert!(
        Command::new("rustc")
            .arg(src)
            .arg("-o")
            .arg(&cli)
            .status()
            .unwrap()
            .success()
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_claude_ahap"))
        .env_clear()
        .env("ENABLE_CLAUDE_SDK", "false")
        .env("CLAUDE_CONFIG_DIR", root)
        .env("CLAUDE_BIN", cli)
        .env("HERDER_CLAUDE_WEB_CONFIG_DIR", root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut rpc = |method: &str, params: Value| {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})
        )
        .unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let mut response: Value = serde_json::from_str(&line).unwrap();
        assert!(response.get("result").is_some(), "{response}");
        response["result"].take()
    };
    let init = rpc(
        "initialize",
        json!({"harness":"claude","ahapVersion":"0.1"}),
    );
    let methods = init["capabilities"]["methods"].as_array().unwrap();
    assert!(methods.contains(&json!("cancelTurn")) && !methods.contains(&json!("changeModel")));
    rpc("init", json!({}));
    assert_eq!(rpc("listSessions", json!({}))[0]["id"], "local");
    let id = json!({"id":"local"});
    assert_eq!(rpc("getTranscript", id.clone()), "User: hello");
    assert_eq!(rpc("getRawTranscript", id.clone())["complete"], true);
    assert_eq!(rpc("stopSession", id.clone())["ok"], false);
    let send = json!({"id":"local","options":{"message":"wait","queue":true}});
    assert_eq!(rpc("sendMessage", send)["ok"], true);
    assert_eq!(rpc("cancelTurn", id.clone())["ok"], false);
    assert_eq!(rpc("stopSession", json!({"id":"session_A"}))["ok"], false);
    assert_eq!(rpc("getSession", id.clone())["status"], "running");
    assert_eq!(rpc("stopSession", id.clone())["ok"], true);
    assert_eq!(rpc("stopSession", id)["ok"], false);
    drop(input);
    assert!(child.wait().unwrap().success());
}

/// The owner launches the shipped runner the way it launches browser
/// harnesses; with several Claude Web accounts it still offers the web reads.
#[test]
fn shipped_runner_serves_claude_with_several_accounts() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let accounts = format!("{}:{}", root.join("rc2").display(), root.join("web").display());
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .args(["--harness", "claude", "--node", "node", "--instance", "claude-web"])
        .env_clear()
        .env("HOME", root)
        .env("ENABLE_CLAUDE_SDK", "false")
        .env("CLAUDE_CONFIG_DIR", root)
        .env("HERDER_CLAUDE_WEB_CONFIG_DIRS", accounts)
        .env("AHAP_VERSION", "0.1")
        .env("AHAP_HARNESS", "claude")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let request = json!({"jsonrpc":"2.0","id":1,"method":"initialize",
        "params":{"harness":"claude","ahapVersion":"0.1"}});
    writeln!(input, "{request}").unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    let methods = response["result"]["capabilities"]["methods"].as_array().unwrap();
    for method in ["getSession", "getSessionMessages", "listChildren", "cancelTurn", "createSession"] {
        assert!(methods.contains(&json!(method)), "{method} missing: {response}");
    }
    drop(input);
    child.kill().ok();
    child.wait().unwrap();
}

/// Live 25.12 23:18: reads of claude.ai chats waited 10 to 40 seconds behind one long one, because herder sends
/// a runner one call at a time unless it says that it answers reads together.
#[test]
fn web_reads_run_together_and_none_is_refused_for_the_others() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    // The login has expired, so a web read stays open until this program renews it.
    fs::write(root.join(".credentials.json"), json!({"claudeAiOauth":{"accessToken":"","expiresAt":1}}).to_string()).unwrap();
    let cli = root.join("cli");
    let go = root.join("go");
    test_support::write_executable(&cli, format!("#!/bin/sh\n[ \"$1\" = mcp ] || exit 0\nuntil [ -e '{}' ]; do sleep 0.02; done\n", go.display()));
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .args(["--harness", "claude", "--node", "node", "--instance", "claude-web"])
        .env("HOME", root)
        .env("ENABLE_CLAUDE_SDK", "false")
        .env("CLAUDE_CONFIG_DIR", root)
        .env("CLAUDE_BIN", &cli)
        .env("HERDER_CLAUDE_WEB_CONFIG_DIRS", root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut ask = |id: usize, method: &str, params: Value| {
        writeln!(input, "{}", json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).unwrap();
    };
    let mut answer = || {
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()
    };
    ask(1, "initialize", json!({"harness":"claude","ahapVersion":"0.1"}));
    assert_eq!(answer()["result"]["capabilities"]["concurrentReads"], true);
    ask(2, "init", json!({}));
    answer();
    let web = 10..30;
    for id in web.clone() {
        ask(id, "getSession", json!({"id": format!("session_{id}")}));
    }
    // A local read answers while all of them are still open: none was refused.
    ask(99, "getSession", json!({"id":"local"}));
    assert_eq!(answer()["id"], 99);
    fs::write(&go, "").unwrap();
    let mut answered: Vec<_> = web.clone().map(|_| answer()).collect();
    answered.sort_by_key(|answer| answer["id"].as_u64());
    for (id, answer) in web.zip(&answered) {
        assert_eq!((&answer["id"], &answer["error"]["message"]), (&json!(id), &json!("Claude Web unavailable or result unknown")));
    }
    drop(input);
    assert!(child.wait().unwrap().success());
}
