use serde_json::{Value, json};
use std::{io, process::Stdio};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const MAX_OUTPUT: u64 = 1024 * 1024;

/// Cancelling a part also cancels children that inherited its pipes.
struct Group(u32);

impl Drop for Group {
    fn drop(&mut self) {
        // The child was made leader before exec. Do not target our own group.
        unsafe { libc::kill(-(self.0 as libc::pid_t), libc::SIGKILL) };
    }
}

pub async fn external(argv: &[String], input: &Value, cwd: Option<&str>) -> Result<Value, String> {
    let Some((exe, args)) = argv.split_first() else {
        return Err("no command".into());
    };
    let mut command = tokio::process::Command::new(exe);
    command
        .args(args)
        .kill_on_drop(true)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = cwd.filter(|cwd| std::path::Path::new(cwd).is_absolute()) {
        command.current_dir(cwd);
    }
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let _group = child.id().map(Group);
    let mut writer = child.stdin.take().expect("piped stdin");
    let mut stdout = child
        .stdout
        .take()
        .expect("piped stdout")
        .take(MAX_OUTPUT + 1);
    let mut stderr = child
        .stderr
        .take()
        .expect("piped stderr")
        .take(MAX_OUTPUT + 1);
    let payload = serde_json::to_vec(input).map_err(|e| e.to_string())?;
    let write = async move {
        match writer.write_all(&payload).await {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            result => result,
        }
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let (status, _, _, _) = tokio::try_join!(
        child.wait(),
        write,
        stdout.read_to_end(&mut out),
        stderr.read_to_end(&mut err),
    )
    .map_err(|e| e.to_string())?;
    if out.len() as u64 > MAX_OUTPUT || err.len() as u64 > MAX_OUTPUT {
        return Err("output exceeded limit".into());
    }
    interpret(
        status.code(),
        &out,
        input["hook_event_name"].as_str().unwrap_or(""),
    )
}

fn interpret(code: Option<i32>, out: &[u8], event: &str) -> Result<Value, String> {
    if code != Some(0) {
        return Err(format!("command exit: {code:?}"));
    }
    if out.iter().all(u8::is_ascii_whitespace) {
        return Ok(json!({}));
    }
    let answer: Value = serde_json::from_slice(out).map_err(|_| "invalid hook JSON".to_owned())?;
    let Some(fields) = answer.as_object() else {
        return Err("hook answer is not an object".into());
    };
    // Validate before joining, so a malformed part cannot invalidate the other
    // answers in harnesses with a strict wire schema.
    for (key, value) in fields {
        let valid = match key.as_str() {
            "continue" | "suppressOutput" => value.is_boolean(),
            "reason" | "stopReason" | "systemMessage" => value.is_string(),
            "decision" => match value.as_str() {
                Some("block") => matches!(
                    event,
                    "PreToolUse" | "PostToolUse" | "UserPromptSubmit" | "Stop" | "SubagentStop"
                ),
                Some("approve") => event == "PreToolUse",
                _ => false,
            },
            "hookSpecificOutput" => value.as_object().is_some_and(|detail| {
                detail.iter().all(|(k, v)| match k.as_str() {
                    "hookEventName" => v == event,
                    "additionalContext" => v.is_string(),
                    "permissionDecision" => {
                        event == "PreToolUse"
                            && matches!(v.as_str(), Some("allow" | "deny" | "ask"))
                    }
                    "permissionDecisionReason" => event == "PreToolUse" && v.is_string(),
                    "updatedInput" => event == "PreToolUse" && v.is_object(),
                    "updatedToolOutput" | "updatedMCPToolOutput" => event == "PostToolUse",
                    _ => false,
                })
            }),
            _ => false,
        };
        if !valid {
            return Err(format!("unsupported answer field: {key}"));
        }
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn distinguishes_explicit_veto_from_command_fault() {
        assert_eq!(interpret(Some(0), b"", "PreToolUse").unwrap(), json!({}));
        assert!(interpret(Some(2), b"", "PreToolUse").is_err());
        assert_eq!(
            interpret(
                Some(0),
                br#"{"decision":"block","reason":"not allowed"}"#,
                "PreToolUse"
            )
            .unwrap()["decision"],
            "block"
        );
        assert!(interpret(Some(1), b"", "PreToolUse").is_err());
        assert!(interpret(Some(0), b"null", "PreToolUse").is_err());
        assert!(
            interpret(
                Some(0),
                br#"{"hookSpecificOutput":{"hookEventName":"Stop"}}"#,
                "PreToolUse"
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn process_timeout_does_not_wait_for_inherited_pipes() {
        let dir = tempfile::tempdir().unwrap();
        let now = Instant::now();
        let hanging = ["/bin/sh".into(), "-c".into(), "sleep 30 & wait".into()];
        let input = json!({});
        let result = tokio::time::timeout(
            Duration::from_millis(50),
            external(&hanging, &input, dir.path().to_str()),
        )
        .await;
        assert!(result.is_err());
        assert!(now.elapsed() < Duration::from_secs(2));
    }
}
