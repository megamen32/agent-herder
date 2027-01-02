//! Exercise the real common hook command with an isolated committed repository.
#![cfg(target_os = "linux")]

use serde_json::{json, Value};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

fn git(cwd: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn hook(home: &Path, cwd: &Path, profile: &str, tool: &str, input: Value) -> Value {
    let mut payload = json!({
        "hook_event_name":"PreToolUse", "cwd":cwd,
        "tool_name":tool, "tool_input":input, "session_id":"fixture"
    });
    match profile {
        "codex" => payload["turn_id"] = json!("fixture-turn"),
        "claude" => payload["prompt_id"] = json!("fixture-prompt"),
        "opencode" => payload["agent_herder_opencode_edit"] = json!(1),
        _ => panic!("unknown hook profile"),
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder-http"))
        .arg("--hook")
        .env("HOME", home)
        .env("CODEX_HOME", home.join(".codex"))
        .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn marked_edit_is_advisory_in_each_native_hook_format() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let home = temp.path().join("home");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(
        repo.join("old.py"),
        "# CI-MARK frozen old size=S to=new.py -- retire old code\n",
    )
    .unwrap();
    std::fs::write(repo.join("fresh.py"), "new()\n").unwrap();
    std::fs::create_dir(repo.join("legacy")).unwrap();
    std::fs::write(repo.join("legacy/.keep"), "").unwrap();
    std::fs::write(
        repo.join("ci-marks.toml"),
        r#"
[[mark]]
kind = "remove"
id = "legacy"
size = "S"
paths = ["legacy/**"]
to = "replacement.py"
text = "Retire the legacy directory."
"#,
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(
        &repo,
        &[
            "-c",
            "user.name=CI fixture",
            "-c",
            "user.email=ci@invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "base",
        ],
    );
    for (profile, tool, input) in [
        (
            "claude",
            "Edit",
            json!({"file_path":"old.py", "old_string":"old", "new_string":"x"}),
        ),
        (
            "opencode",
            "patch",
            json!({"patchText":"*** Begin Patch\n*** Delete File: old.py\n*** End Patch"}),
        ),
        (
            "codex",
            "apply_patch",
            json!({"command":"*** Begin Patch\n*** Update File: old.py\n@@\n-old\n+x\n*** End Patch"}),
        ),
    ] {
        let answer = hook(&home, &repo, profile, tool, input);
        let detail = &answer["hookSpecificOutput"];
        let text = detail["additionalContext"].as_str().unwrap_or("");
        assert!(
            text.contains("old.py") && text.contains("new.py"),
            "missing replacement: {answer}"
        );
        assert!(detail["permissionDecision"].is_null(), "{answer}");
        assert!(detail["updatedInput"].is_null(), "{answer}");
        assert!(answer["decision"].is_null(), "{answer}");
    }
    let answer = hook(
        &home,
        &repo,
        "claude",
        "Write",
        json!({"file_path":"legacy/new.py"}),
    );
    assert!(
        answer["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .is_some_and(|text| text.contains("replacement.py")),
        "{answer}"
    );
    for (tool, path) in [
        ("Edit", "fresh.py"),
        ("Write", "new.py"),
        ("Read", "old.py"),
        ("Edit", "../outside.py"),
    ] {
        let answer = hook(&home, &repo, "claude", tool, json!({"file_path":path}));
        assert!(
            answer["hookSpecificOutput"]["additionalContext"].is_null(),
            "{answer}"
        );
        assert!(answer["decision"].is_null(), "{answer}");
    }
}
