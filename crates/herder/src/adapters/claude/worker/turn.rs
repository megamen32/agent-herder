use super::*;
use std::{
    io::{BufRead, BufReader},
    time::Duration,
};

fn cache() -> Option<PathBuf> {
    Some(PathBuf::from(env::var_os("HOME")?).join(".cache/agent-herder/claude-limit.json"))
}
pub(in crate::adapters) fn cached_plan() -> Option<Value> {
    serde_json::from_reader(File::open(cache()?).ok()?).ok()
}

fn plan(line: &str) -> Option<Value> {
    let usage = crate::adapters::limit_resets::usage::claude(line).ok()?;
    let windows: Vec<_> = [("session", usage.session), ("weekly", usage.weekly)]
        .into_iter()
        .filter_map(|(name, meter)| {
            let meter = meter?;
            Some(json!({"window":name,"used_percent":meter.used,"reset_at":meter.resets_at_ms.map(|t|t/1000)}))
        }).collect();
    Some(json!({"provider":"claude","windows":windows}))
}
fn publish(line: &str) -> io::Result<()> {
    if let (Some(path), Some(value)) = (cache(), plan(line)) {
        fs::create_dir_all(path.parent().unwrap())?;
        atomic(&path, &value)?;
    }
    Ok(())
}

#[derive(Default, Debug, PartialEq)]
enum Outcome {
    #[default]
    Unknown,
    Answer(String),
    Quota(Option<i64>),
    Stopped,
}

fn event(previous: Outcome, v: &Value, id: &str) -> Outcome {
    if v["session_id"].as_str().is_some_and(|s| s != id) || matches!(previous, Outcome::Quota(_)) {
        return previous;
    }
    match v["type"].as_str() {
        Some("rate_limit_event") if v["rate_limit_info"]["status"] == "rejected" => {
            Outcome::Quota(v["rate_limit_info"]["resetsAt"].as_i64())
        }
        Some("result") if v["subtype"] == "success" && v["is_error"] != true => v["result"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map_or(Outcome::Unknown, |s| Outcome::Answer(s.into())),
        Some("result") => Outcome::Unknown,
        _ => previous,
    }
}

fn execute(dir: &Path, row: &Value, mode: &str) -> io::Result<Outcome> {
    let info = &row["info"];
    let id = info["id"].as_str().unwrap();
    let messages = row["messages"].as_array().unwrap();
    let stop = dir.join(format!("stop-{}", row["turn"].as_str().unwrap()));
    if stop.exists() {
        return Ok(Outcome::Stopped);
    }
    let mut command = Command::new(env::var_os("CLAUDE_BIN").unwrap_or_else(|| "claude".into()));
    crate::child_env::strip_owner_credentials(&mut command);
    for key in [
        TASK,
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
    ] {
        command.env_remove(key);
    }
    let mut child = command
        .current_dir(info["cwd"].as_str().unwrap())
        .args([
            "-p",
            "--verbose",
            "--output-format",
            "stream-json",
            "--model",
            info["model"].as_str().unwrap(),
            "--permission-mode",
            mode,
            if messages.len() == 1 {
                "--session-id"
            } else {
                "--resume"
            },
            id,
            "--strict-mcp-config",
            "--allowedTools",
            "Read",
            "Glob",
            "Grep",
            "Edit",
            "Write",
            "Bash",
        ])
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    let session = id.to_owned();
    let reader = thread::spawn(move || {
        let mut outcome = Outcome::Unknown;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if v["type"] == "rate_limit_event" {
                let _ = publish(&line);
            }
            outcome = event(outcome, &v, &session);
        }
        outcome
    });
    let mut input = child.stdin.take().unwrap();
    let prompt = messages.last().unwrap()["text"]
        .as_str()
        .unwrap()
        .to_owned();
    thread::spawn(move || {
        let _ = input.write_all(prompt.as_bytes());
    });
    loop {
        if let Some(status) = child.try_wait()? {
            let result = reader.join().unwrap_or_default();
            return Ok(if status.success() || matches!(result, Outcome::Quota(_)) {
                result
            } else {
                Outcome::Unknown
            });
        }
        if stop.exists() {
            // This unreaped child owns its own process group, including shell tools.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            child.wait()?;
            return Ok(Outcome::Stopped);
        }
        thread::sleep(Duration::from_millis(50));
    }
}

pub(super) fn run(dir: &Path, mode: &str) -> io::Result<()> {
    let mut row = read(dir)?;
    if row["info"]["status"] != "running" {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let outcome = execute(dir, &row, mode).unwrap_or_default();
    let at = now();
    let status = match outcome {
        Outcome::Answer(text) => {
            let message = json!({"id":uuid()?,"sessionId":row["info"]["id"],"role":"assistant","text":text,"timestamp":at,"endTurn":true,"completionStatus":"finished_successfully"});
            row["messages"].as_array_mut().unwrap().push(message);
            row["info"]["event"] = json!("completed");
            "idle"
        }
        Outcome::Quota(reset) => {
            row["info"]["failure"] =
                json!(json!({"message":"quota exhausted","resetsAt":reset}).to_string());
            "failed"
        }
        Outcome::Unknown => "unknown",
        Outcome::Stopped => "stopped",
    };
    row["info"]["lastActivity"] = json!(at);
    row["info"]["nativeLastTurn"]["status"] = json!(match status {
        "idle" => "completed",
        "stopped" => "interrupted",
        other => other,
    });
    row["info"]["status"] = json!(status);
    atomic(&dir.join("session"), &row)
}

#[test]
fn streamed_results() {
    for (line, expected) in [
        (json!({"type":"assistant"}), Outcome::Unknown),
        (
            json!({"type":"result","subtype":"success","result":"ok"}),
            Outcome::Answer("ok".into()),
        ),
        (
            json!({"type":"result","subtype":"success","result":"other","session_id":"x"}),
            Outcome::Unknown,
        ),
        (
            json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":42}}),
            Outcome::Quota(Some(42)),
        ),
    ] {
        assert_eq!(event(Outcome::Unknown, &line, "s"), expected);
    }
    let line = json!({"type":"rate_limit_event","rate_limit_info":{"rateLimitType":"seven_day","utilization":0.25,"resetsAt":42}});
    assert_eq!(
        plan(&line.to_string()).unwrap()["windows"][0],
        json!({"window":"weekly","used_percent":25.0,"reset_at":42})
    );
}
