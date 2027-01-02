//! Exercise the real common hook command with an isolated committed repository.
#![cfg(target_os = "linux")]

use serde_json::{Value, json};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

fn git(cwd: &Path, args: &[&str]) {
    let output = Command::new("git").args(args).current_dir(cwd).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

fn hook(home: &Path, cwd: &Path, codex: bool, tool: &str, input: Value) -> Value {
    let mut payload = json!({
        "hook_event_name":"PreToolUse", "cwd":cwd,
        "tool_name":tool, "tool_input":input, "session_id":"fixture"
    });
    if codex {
        payload["turn_id"] = json!("fixture-turn");
    } else {
        payload["prompt_id"] = json!("fixture-prompt");
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder-http"))
        .arg("--hook")
        .env("HOME", home)
        .env("CODEX_HOME", home.join(".codex"))
        .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn().unwrap();
    child.stdin.take().unwrap().write_all(payload.to_string().as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn marked_edit_is_advisory_for_both_native_hook_formats() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let home = temp.path().join("home");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("old.py"), "# CI-MARK frozen old size=S to=new.py -- retire old code\n").unwrap();
    std::fs::write(repo.join("fresh.py"), "new()\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["-c", "user.name=CI fixture", "-c", "user.email=ci@invalid", "-c", "commit.gpgsign=false", "commit", "-qm", "base"]);
    for (codex, tool, input) in [
        (false, "Edit", json!({"file_path":"old.py", "old_string":"old", "new_string":"x"})),
        (true, "apply_patch", json!({"patch":"*** Begin Patch\n*** Update File: old.py\n@@\n-old\n+x\n*** End Patch"})),
    ] {
        let answer = hook(&home, &repo, codex, tool, input);
        let detail = &answer["hookSpecificOutput"];
        let text = detail["additionalContext"].as_str().unwrap_or("");
        assert!(text.contains("old.py") && text.contains("new.py"), "missing replacement: {answer}");
        assert!(detail["permissionDecision"].is_null(), "{answer}");
        assert!(detail["updatedInput"].is_null(), "{answer}");
        assert!(answer["decision"].is_null(), "{answer}");
    }
    for (tool, path) in [("Edit", "fresh.py"), ("Read", "old.py"), ("Edit", "../outside.py")] {
        let answer = hook(&home, &repo, false, tool, json!({"file_path":path}));
        assert!(answer["hookSpecificOutput"]["additionalContext"].is_null(), "{answer}");
        assert!(answer["decision"].is_null(), "{answer}");
    }
}
