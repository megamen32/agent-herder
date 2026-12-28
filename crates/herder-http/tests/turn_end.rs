//! The Stop hook as Codex and Claude Code start it: the command of the plugin
//! in `plugins/agent-herder`, the real binary as the running herder, a topic
//! file and the harness's JSON on stdin.
#![cfg(target_os = "linux")]

use std::{io::Write, os::unix::fs::PermissionsExt, path::Path, process::{Command, Stdio}};

const PLUGIN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../plugins/agent-herder");

fn plugin_command(event: &str) -> String {
    let hooks = std::fs::read_to_string(Path::new(PLUGIN).join("hooks/hooks.json")).unwrap();
    let hooks: serde_json::Value = serde_json::from_str(&hooks).unwrap();
    hooks["hooks"][event][0]["hooks"][0]["command"].as_str().unwrap().to_owned()
}

#[test]
fn a_session_with_an_item_in_work_is_asked_and_any_other_may_stop() {
    let dir = tempfile::tempdir().unwrap();
    let topics = dir.path().join("topics");
    std::fs::create_dir_all(&topics).unwrap();
    let at = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now() - std::time::Duration::from_secs(7200)).to_rfc3339();
    let lines = format!(
        "{{\"type\":\"join\",\"from\":\"b\",\"session\":\"codex:1\"}}\n{{\"type\":\"task\",\"from\":\"b\",\"id\":\"fix-1\",\"text\":\"x\",\"state\":\"active\",\"at\":\"{at}\"}}\n"
    );
    std::fs::write(topics.join("t.jsonl"), lines).unwrap();
    // The running herder: this one waits for its input until the test is over.
    let mut herder = Command::new(env!("CARGO_BIN_EXE_herder-http")).arg("--hook").stdin(Stdio::piped()).spawn().unwrap();
    let systemctl = dir.path().join("systemctl");
    let hook = |event: &str, input: &str, main_pid: u32| {
        std::fs::write(&systemctl, format!("#!/bin/sh\necho {main_pid}\n")).unwrap();
        std::fs::set_permissions(&systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:{}", dir.path().display(), std::env::var("PATH").unwrap());
        let mut hook = Command::new("sh");
        hook.args(["-c", &plugin_command(event)]).env("CLAUDE_PLUGIN_ROOT", PLUGIN).env("PATH", path).env("AGENT_HERDER_CHANNEL_DIR", dir.path());
        let mut hook = hook.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        // A hook without a herder may be gone before it reads.
        let _ = hook.stdin.take().unwrap().write_all(input.as_bytes());
        let done = hook.wait_with_output().unwrap();
        assert!(done.status.success());
        String::from_utf8(done.stdout).unwrap()
    };
    let working = r#"{"session_id":"1","hook_event_name":"Stop","stop_hook_active":false}"#;
    let asked = hook("Stop", working, herder.id());
    assert!(asked.contains(r#""decision":"block""#) && asked.contains("fix-1"), "{asked}");
    for free in [r#"{"session_id":"1","hook_event_name":"Stop","stop_hook_active":true}"#, r#"{"session_id":"2","hook_event_name":"Stop"}"#, "no json"] {
        assert_eq!(hook("Stop", free, herder.id()).trim(), "{}", "{free}");
    }
    assert_eq!(hook("Stop", working, 0).trim(), "{}", "no herder on this machine");
    for event in ["PreToolUse", "PostToolUse"] {
        let tool = format!(r#"{{"session_id":"1","hook_event_name":"{event}","tool_name":"Bash"}}"#);
        assert_eq!(hook(event, &tool, herder.id()).trim(), "{}", "nothing to say about a tool yet");
    }
    herder.kill().unwrap();
    herder.wait().unwrap();
}
