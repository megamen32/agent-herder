//! The Stop hook as Codex and Claude Code start it: the real binary, a topic
//! file and the harness's JSON on stdin.

use std::{io::Write, process::{Command, Stdio}};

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
    let stop = |input: &str| {
        let mut hook = Command::new(env!("CARGO_BIN_EXE_herder-http"));
        hook.args(["--turn-end", "codex"]).env("AGENT_HERDER_CHANNEL_DIR", dir.path());
        let mut hook = hook.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        hook.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        String::from_utf8(hook.wait_with_output().unwrap().stdout).unwrap()
    };
    let asked = stop(r#"{"session_id":"1","hook_event_name":"Stop","stop_hook_active":false}"#);
    assert!(asked.contains(r#""decision":"block""#) && asked.contains("fix-1"), "{asked}");
    for free in [r#"{"session_id":"1","stop_hook_active":true}"#, r#"{"session_id":"2"}"#, "no json"] {
        assert_eq!(stop(free).trim(), "{}", "{free}");
    }
}
