use super::*;
use std::{
    io::{BufRead, BufReader},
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
        if let Ok(file) = File::open(&path) {
            if let Ok(previous) = serde_json::from_reader::<_, Value>(file) {
                for key in ["item_cost_model", "item_cost_usd"] {
                    if !previous[key].is_null() { value[key] = previous[key].clone(); }
                }
            }
        }
        fs::create_dir_all(path.parent().unwrap())?;
        atomic(&path, &value)?;
    }
    Ok(())
}

fn publish_cost(model: &str, cost: f64) -> io::Result<()> {
    if let Some(path) = cache() {
        let mut plan = File::open(&path)
            .ok()
            .and_then(|file| serde_json::from_reader(file).ok())
            .unwrap_or_else(|| json!({"provider":"claude","windows":[]}));
        plan["item_cost_model"] = json!(model);
        plan["item_cost_usd"] = json!(cost);
        plan["observed_ms"] = json!(chrono::Utc::now().timestamp_millis());
        fs::create_dir_all(path.parent().unwrap())?;
        atomic(&path, &plan)?;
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

#[test]
fn finished_turn_cost_is_taken_from_model_usage() {
    let result = json!({"type":"result","subtype":"success","result":"ok","modelUsage":{"claude-opus":{"costUSD":0.42}}});
    assert_eq!(turn_cost(&result, "claude-opus"), Some(0.42));
}

fn turn_cost(result: &Value, model: &str) -> Option<f64> {
    result["modelUsage"][model]["costUSD"].as_f64().filter(|cost| cost.is_finite() && *cost >= 0.0)
}

// Keep the leader's PID reserved until its shell tools have been signalled.
fn exited(pid: u32) -> io::Result<bool> {
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        if libc::waitid(
            libc::P_PID,
            pid,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        ) == -1
        {
            return Err(io::Error::last_os_error());
        }
        Ok(info.si_pid() != 0)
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
    let model = info["model"].as_str().unwrap().to_owned();
    let reader = thread::spawn(move || {
        let mut outcome = Outcome::Unknown;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if v["type"] == "rate_limit_event" {
                let _ = publish(&line);
            }
            if v["type"] == "result" && v["subtype"] == "success" {
                if let Some(cost) = turn_cost(&v, &model) {
                    let _ = publish_cost(&model, cost);
                }
            }
            outcome = event(outcome, &v, &session);
            if v["type"] == "result" && v["session_id"].as_str().is_none_or(|s| s == session) {
                break;
            }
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
    while !stop.exists() && !exited(child.id())? {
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
            return Ok(Outcome::Unknown);
        }
        thread::sleep(Duration::from_millis(20));
    }
    if stop.exists() {
        return Ok(Outcome::Stopped);
    }
    let result = reader.join().unwrap_or_default();
    Ok(if status.success() || matches!(result, Outcome::Quota(_)) {
        result
    } else {
        Outcome::Unknown
    })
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
