use super::*;
use std::{
    io::{BufRead, BufReader},
    os::unix::process::ExitStatusExt,
    time::Duration,
};

fn cache() -> Option<PathBuf> {
    Some(PathBuf::from(env::var_os("HOME")?).join(".cache/agent-herder/claude-limit.json"))
}
pub(in crate::adapters) fn cached_plan(router: Option<Value>) -> Option<Value> {
    let cached = cache().and_then(|path| {
        let file = File::open(path).ok()?;
        let modified = file.metadata().ok()?.modified().ok()?;
        let mut plan: Value = serde_json::from_reader(file).ok()?;
        plan["observed_ms"] =
            json!(chrono::DateTime::<chrono::Utc>::from(modified).timestamp_millis());
        fresh_plan(plan, chrono::Utc::now().timestamp())
    });
    newest([router, cached])
}

fn newest(plans: [Option<Value>; 2]) -> Option<Value> {
    plans
        .into_iter()
        .flatten()
        .filter(|p| p["windows"].as_array().is_some_and(|w| !w.is_empty()))
        .max_by_key(|p| p["observed_ms"].as_i64())
}

#[test]
fn latest_usable_reading_wins() {
    let row = |time| Some(json!({"observed_ms":time,"windows":[{"window":"weekly"}]}));
    for pair in [[row(1), row(2)], [row(2), row(1)], [row(2), None]] {
        assert_eq!(newest(pair), row(2));
    }
}

fn fresh_plan(mut plan: Value, now: i64) -> Option<Value> {
    let windows = plan["windows"].as_array_mut()?;
    windows.retain_mut(|w| {
        let Some(reset) = w["reset_at"].as_i64().filter(|r| *r <= now) else {
            return true;
        };
        if w["window"] != "weekly" {
            return false;
        }
        let week = 604_800;
        w["reset_at"] = json!(now + week - (now - reset) % week);
        w["used_percent"] = json!(0);
        w["estimated"] = json!(true);
        true
    });
    (!windows.is_empty()).then_some(plan)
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
        let mut value = value;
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
    /// Ended by a signal before any result line: recovery may continue it once.
    Killed,
}

/// What the CLI printed: the outcome so far and whether a result line came.
#[derive(Default, Debug, PartialEq)]
struct Read {
    outcome: Outcome,
    result: bool,
}

/// Decides how a finished CLI run ends. `read` is None when a descendant still
/// holds the pipe. The helper's group SIGKILL comes only after the CLI has
/// already exited (or after a stop, decided earlier), so `signal` is never ours.
fn settle(success: bool, signal: Option<i32>, read: Option<Read>) -> Outcome {
    let read = read.unwrap_or_default();
    match read.outcome {
        quota @ Outcome::Quota(_) => quota,
        outcome if success => outcome,
        _ if signal.is_some() && !read.result => Outcome::Killed,
        _ => Outcome::Unknown,
    }
}

#[test]
fn settle_table() {
    use Outcome::{Killed, Quota, Unknown};
    let read = |outcome, result| Some(Read { outcome, result });
    let answer = || Outcome::Answer("ok".into());
    for (success, signal, read, expected) in [
        (true, None, read(answer(), true), answer()),
        (true, None, None, Unknown),
        (false, None, read(Unknown, false), Unknown),
        (false, None, read(Quota(Some(1)), false), Quota(Some(1))),
        (false, Some(15), read(Unknown, false), Killed),
        (false, Some(9), read(Unknown, false), Killed),
        (false, Some(9), None, Killed),
        (false, Some(9), read(Quota(None), false), Quota(None)),
        (false, Some(15), read(Unknown, true), Unknown),
        (false, Some(15), read(answer(), true), Unknown),
    ] {
        assert_eq!(settle(success, signal, read), expected);
    }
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
            if messages.len() == 1 && row["resumed"] != true {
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
    // Record the CLI before giving it work: the helper can die first.
    let mut running = row.clone();
    running["process"] = json!(crate::process::capture_process(child.id(), "local")?);
    if let Err(error) = atomic(&dir.join("session"), &running) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    let stdout = child.stdout.take().unwrap();
    let session = id.to_owned();
    let usage = dir.join("usage.jsonl");
    let reader = thread::spawn(move || {
        let mut read = Read::default();
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if v["type"] == "rate_limit_event" {
                let _ = publish(&line);
            }
            if matches!(v["type"].as_str(), Some("assistant" | "result"))
                && v["session_id"].as_str().is_none_or(|s| s == session)
                && let Ok(mut file) = File::options().append(true).create(true).open(&usage)
            {
                let m = &v["message"];
                let mut models = v["modelUsage"].clone();
                for (_, u) in models.as_object_mut().into_iter().flatten() {
                    if let Some(fields) = u.as_object_mut() {
                        fields.retain(|k, v| {
                            v.is_number() && (k.ends_with("Tokens") || k == "costUSD")
                        });
                    }
                }
                let record = json!({"timestamp":now(),"type":v["type"],"message":{"model":m["model"],"id":m["id"]},
                    "isSidechain":!v["parent_tool_use_id"].is_null(),"modelUsage":models});
                let _ = writeln!(file, "{record}");
            }
            read.outcome = event(read.outcome, &v, &session);
            if v["type"] == "result" && v["session_id"].as_str().is_none_or(|s| s == session) {
                read.result = true;
                break;
            }
        }
        read
    });
    let mut input = child.stdin.take().unwrap();
    let prompt = if row["resumed"] == true {
        "Your turn was cut off by a Herder restart. Continue where you left off."
    } else {
        messages.last().unwrap()["text"].as_str().unwrap()
    }
    .to_owned();
    thread::spawn(move || {
        let _ = input.write_all(prompt.as_bytes());
    });
    while !stop.exists() && !crate::process::child_exited_without_reap(child.id())? {
        thread::sleep(Duration::from_millis(50));
    }
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let status = child.wait()?;
    // A detached descendant may still hold the pipe after a crash.
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while !reader.is_finished() && !stop.exists() {
        if std::time::Instant::now() >= deadline {
            return Ok(settle(status.success(), status.signal(), None));
        }
        thread::sleep(Duration::from_millis(20));
    }
    if stop.exists() {
        return Ok(Outcome::Stopped);
    }
    let read = reader.join().unwrap_or_default();
    Ok(settle(status.success(), status.signal(), Some(read)))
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
        Outcome::Unknown | Outcome::Quota(_) | Outcome::Killed if row["resumed"] == true => {
            "failed"
        }
        // The row on disk stays "running" with the dead CLI; once this helper exits and frees
        // the lock, reconcile (a Herder restart or the next poll) continues it once.
        Outcome::Killed => return Ok(()),
        Outcome::Quota(reset) => {
            row["info"]["failure"] =
                json!(json!({"message":"quota exhausted","resetsAt":reset}).to_string());
            "failed"
        }
        Outcome::Unknown => {
            mark_unknown(&mut row);
            "unknown"
        }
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
fn weekly_reset_rolls_forward() {
    for (now, next) in [(10, 604810), (604811, 1209610)] {
        let plan = json!({"windows":[{"window":"weekly","used_percent":100,"reset_at":10}]});
        let current = fresh_plan(plan, now).unwrap();
        let week = &current["windows"][0];
        assert_eq!(week["reset_at"], next);
        assert_eq!(week["used_percent"], 0);
        assert_eq!(week["estimated"], true);
    }
}

#[test]
fn expired_windows_are_unknown() {
    let plan = json!({"windows":[{"reset_at":10},{"reset_at":20}]});
    for (now, count) in [(9, 2), (10, 1), (21, 0)] {
        let current = fresh_plan(plan.clone(), now);
        assert_eq!(
            current.map_or(0, |p| p["windows"].as_array().unwrap().len()),
            count
        );
    }
    assert!(fresh_plan(plan, 20).is_none());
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
