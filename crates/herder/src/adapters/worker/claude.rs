use super::*;
#[path = "turn/owned.rs"]
mod owned;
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
        fs::create_dir_all(path.parent().unwrap())?;
        atomic(&path, &value)?;
    }
    Ok(())
}

pub(super) const DRIVER: Driver = Driver {
    harness: "claude",
    home: "CLAUDE_CONFIG_DIR",
    default_model: "sonnet",
    punctuation: b"._-:",
    resume_error: |_| None,
    execute,
};
pub(in crate::adapters) fn serve() -> io::Result<()> {
    use super::owner_binding::{OWNER_BINDING_ENV, OwnerLaunchBinding};
    let metadata = env::var(OWNER_BINDING_ENV).ok();
    let launch_args = env::args().skip(1).collect::<Vec<_>>();
    let question_owner = match OwnerLaunchBinding::from_launch(metadata.as_deref(), &launch_args) {
        Ok(binding) => binding,
        Err(_) => {
            // A mismatch disables metadata propagation, not ordinary
            // worker execution. No fallback owner identity is invented.
            crate::adapters::chatgpt::diag_emit("Claude question owner binding unavailable");
            None
        }
    };
    let root = env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .ok_or(io::ErrorKind::InvalidInput)?
        .join("herder-workers");
    let mode = env::var(MODE).map_err(|_| io::ErrorKind::InvalidInput)?;
    if !matches!(mode.as_str(), "dontAsk" | "acceptEdits") {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    serve_bound(&DRIVER, root, &mode, question_owner, io::stdout().lock())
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

fn observe_frame(line: &str, v: &Value, session: &str, usage: &Path) {
    if v["type"] == "rate_limit_event" {
        let _ = publish(line);
    }
    if matches!(v["type"].as_str(), Some("assistant" | "result"))
        && v["session_id"].as_str().is_none_or(|s| s == session)
        && let Ok(mut file) = File::options().append(true).create(true).open(usage)
    {
        let m = &v["message"];
        let mut models = v["modelUsage"].clone();
        for (_, u) in models.as_object_mut().into_iter().flatten() {
            if let Some(fields) = u.as_object_mut() {
                fields.retain(|k, v| v.is_number() && (k.ends_with("Tokens") || k == "costUSD"));
            }
        }
        let record = json!({"timestamp":now(),"type":v["type"],"message":{"model":m["model"],"id":m["id"]},
            "isSidechain":!v["parent_tool_use_id"].is_null(),"modelUsage":models});
        let _ = writeln!(file, "{record}");
    }
}

fn execute(
    dir: &Path,
    row: &mut Value,
    stop: &Path,
    mode: &str,
    owner: Option<super::owner_ipc::ChildChannel>,
) -> io::Result<Outcome> {
    let info = &row["info"];
    let id = info["id"].as_str().unwrap();
    let messages = row["messages"].as_array().unwrap();
    let mut command = Command::new(env::var_os("CLAUDE_BIN").unwrap_or_else(|| "claude".into()));
    crate::child_env::strip_owner_credentials(&mut command);
    for key in [
        TASK,
        super::owner_binding::OWNER_BINDING_ENV,
        "HERDER_CLAUDE_QUESTION_IPC_FD",
        super::owner_ipc::GENERATION_ENV,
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
    if owner.is_some() {
        command.args([
            "--input-format",
            "stream-json",
            "--permission-prompt-tool",
            "stdio",
        ]);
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
    record_process(dir, row, &mut child)?;
    let stdout = child.stdout.take().unwrap();
    let session = id.to_owned();
    let usage = dir.join("usage.jsonl");
    let prompt = prompt(row).to_owned();
    if let Some(owner) = owner {
        return owned::drive(child, stdout, owner, prompt, &session, &usage, stop);
    }
    let reader = thread::spawn(move || {
        let mut outcome = Outcome::Unknown;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            observe_frame(&line, &v, &session, &usage);
            outcome = event(outcome, &v, &session);
            if v["type"] == "result" && v["session_id"].as_str().is_none_or(|s| s == session) {
                break;
            }
        }
        outcome
    });
    let mut input = child.stdin.take().unwrap();
    thread::spawn(move || {
        let _ = input.write_all(prompt.as_bytes());
    });
    let status = supervise(child, stop)?;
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

#[cfg(test)]
pub(in crate::adapters::worker) fn verify_native_actor_fixture(
    channel: super::owner_ipc::ChildChannel,
) {
    let dir = tempfile::tempdir().unwrap();
    let script =
        super::native_stream::tests::SCRIPT.replace("fixture-connection", "fixture-generation");
    let mut child = Command::new("python3")
        .args(["-u", "-c", &script])
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    assert_eq!(
        owned::drive(
            child,
            stdout,
            channel,
            "fixture prompt".into(),
            "fixture-session",
            &dir.path().join("usage"),
            &dir.path().join("stop")
        )
        .unwrap(),
        Outcome::Answer("fixture answer".into())
    );
}
