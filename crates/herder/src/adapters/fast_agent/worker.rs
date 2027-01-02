//! FastAgent as a coding worker: the shared durable runner starts one `go` per turn.
use crate::adapters::claude::worker::{
    atomic, ended, now, record_process, recovery_attempts, serve_driver, supervise, uuid, Driver,
    Outcome, TASK,
};
use serde_json::{json, Value};
use std::{
    env,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    os::fd::{AsFd, AsRawFd},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[path = "worker/session.rs"]
mod session;

pub const HARNESS: &str = "fast-agent";
const RECOVERY_LIMIT: u64 = 2;

pub fn runner_args(args: &[String]) -> bool {
    crate::adapters::claude::worker_args(args, HARNESS)
}

pub fn serve() -> io::Result<()> {
    let bin = PathBuf::from(env::var_os("FAST_AGENT_BIN").ok_or(io::ErrorKind::InvalidInput)?);
    if !bin.is_absolute() || !bin.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let driver = Driver {
        harness: HARNESS,
        home: "FAST_AGENT_HOME",
        default_model: "responses.gpt-6.3-astra?reasoning=low",
        punctuation: b"._-:?=&/+",
        interruption_failure: Some(crate::error::FAST_AGENT_RESTART_UNAVAILABLE),
        execute,
    };
    serve_driver(&driver, "", None)
}

fn native_id(trace: &Value, previous: Option<&str>) -> Option<String> {
    let id = trace["session_id"].as_str()?;
    (session::safe_id(id) && previous.is_none_or(|old| old == id)).then(|| id.to_owned())
}

fn continuation(task: &str, worktree: &str, git_status: Option<&str>) -> String {
    let changes = match git_status {
        Some(status) => status.lines().take(6).collect::<Vec<_>>().join("; "),
        None => "git status unavailable".into(),
    };
    let changes: String = changes.chars().take(500).collect();
    format!(
        "Your turn was cut off by a Herder restart. Continue in the same worktree ({worktree}; {changes}). Inspect the existing changes and receipts first; do not redo completed work or repeat a send without checking its receipt.\n\nOriginal task:\n{task}"
    )
}

fn git_status(cwd: &str) -> Option<String> {
    let output = Command::new("git")
        .current_dir(cwd)
        .env_remove(TASK)
        .args([
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "status",
            "--short",
            "--branch",
        ])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn retry_recovery(attempt: u64, outcome: Outcome) -> Outcome {
    if (1..RECOVERY_LIMIT).contains(&attempt)
        && matches!(outcome, Outcome::Unknown | Outcome::Failed(_))
    {
        Outcome::Cut
    } else {
        outcome
    }
}

fn trajectory_answer(trace: &Value) -> Option<String> {
    // A resumed export includes earlier turns; never use their answer.
    let step = trace["steps"]
        .as_array()?
        .iter()
        .rev()
        .take_while(|step| step["source"] != "user")
        .find(|step| step["source"] == "agent")?;
    let mut answer = match &step["message"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    answer.truncate(answer.trim_end().len());
    (!answer.is_empty()).then_some(answer)
}

fn failure(stderr: &str) -> Outcome {
    // FastAgent logs the previous error before its retry notice, or on the same
    // line in viewport mode. Only diagnostics from the final attempt count.
    let terminal = stderr
        .lines()
        .rev()
        .take_while(|line| !line.to_ascii_lowercase().contains("retrying in "));
    if terminal.clone().any(|line| {
        let lower = line.to_ascii_lowercase();
        [
            "429",
            "quota exceeded",
            "insufficient_quota",
            "quota exhausted",
            "rate_limit",
            "rate limit",
            "too many requests",
            "usage limit",
        ]
        .iter()
        .any(|s| lower.contains(*s))
    }) {
        return Outcome::Quota(None);
    }
    let mut lines = terminal
        .filter(|line| !line.trim().is_empty())
        .take(3)
        .map(|line| {
            let lower = line.to_ascii_lowercase();
            if [
                "key",
                "sk-",
                "token",
                "bearer",
                "authorization",
                "secret",
                "password",
                "://",
            ]
            .iter()
            .any(|s| lower.contains(*s))
                || line.split_whitespace().any(|s| s.len() > 40)
            {
                "[redacted]"
            } else {
                line
            }
        })
        .collect::<Vec<_>>();
    lines.reverse();
    Outcome::Failed(if lines.is_empty() {
        "FastAgent returned no answer".into()
    } else {
        lines.join("\n").chars().take(1024).collect()
    })
}

#[test]
fn resumed_trace_bills_only_new_calls() {
    let trace = json!({"steps":[{"source":"user"},{"source":"agent","metrics":{"prompt_tokens":10,"completion_tokens":3}},
        {"source":"user"},{"source":"agent","metrics":{"prompt_tokens":25,"cached_tokens":8,"completion_tokens":4}}],
        "final_metrics":{"total_prompt_tokens":35,"total_cached_tokens":8,"total_completion_tokens":7}});
    let result = usage(
        &trace,
        &Value::Null,
        "responses.gpt-6.3-astra?reasoning=low",
    )
    .unwrap();
    assert_eq!(
        result["modelUsage"]["gpt-6.3-astra"],
        json!({"inputTokens":17,"cacheReadInputTokens":8,"outputTokens":4})
    );
}

fn usage(trace: &Value, session: &Value, spec: &str) -> Option<Value> {
    let metrics = &trace["final_metrics"];
    let summary = &session["analysis"]["usage_summary"];
    // Resume exports earlier turns too. Only the last user request belongs to this receipt.
    let steps = trace["steps"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let latest = steps
        .rsplit(|step| step["source"] == "user")
        .next()
        .unwrap_or_default();
    let resumed = steps
        .iter()
        .filter(|s| s["source"] == "user")
        .nth(1)
        .is_some();
    let calls = latest
        .iter()
        .filter(|s| s["metrics"]["prompt_tokens"].is_number())
        .count();
    let count = |key: &str, fallback: &str, step_key: &str| {
        if resumed && calls > 0 {
            return Some(
                latest
                    .iter()
                    .filter_map(|s| s["metrics"][step_key].as_u64())
                    .sum::<u64>(),
            );
        }
        metrics[key].as_u64().or_else(|| summary[fallback].as_u64())
    };
    let prompt = count("total_prompt_tokens", "prompt_tokens", "prompt_tokens")?;
    let cached = count("total_cached_tokens", "cache_read_tokens", "cached_tokens")
        .unwrap_or_default()
        .min(prompt);
    let output = count(
        "total_completion_tokens",
        "completion_tokens",
        "completion_tokens",
    )?;
    let model = trace["agent"]["model_name"]
        .as_str()
        .or_else(|| summary["model"].as_str())
        .unwrap_or(spec);
    let model = model.split('?').next()?;
    let model = model
        .split_once('.')
        .filter(|(p, _)| matches!(*p, "anthropic" | "responses" | "openai"))
        .map_or(model, |(_, m)| m);
    let provider = if spec.starts_with("anthropic.") {
        "claude"
    } else {
        "codex"
    };
    Some(
        json!({"type":"result","provider":provider,"calls":calls.max(1),"modelUsage":{(model):{"inputTokens":prompt.saturating_sub(cached),"cacheReadInputTokens":cached,"outputTokens":output}}}),
    )
}

fn load(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn execute(
    dir: &Path,
    row: &mut Value,
    _mode: &str,
    _owner: Option<crate::adapters::claude::owner_ipc::ChildChannel>,
) -> io::Result<Outcome> {
    let attempt = recovery_attempts(row);
    let result = execute_cli(dir, row);
    if attempt == 0 {
        return result;
    }
    Ok(retry_recovery(
        attempt,
        result.unwrap_or_else(|_| {
            Outcome::Failed("FastAgent could not continue the worker after a restart".into())
        }),
    ))
}

// The detached helper inherited the turn lock on stdin. Keep a duplicate in
// the CLI (not its stdin) so even a crash before record_process cannot allow
// two workers to overlap. The duplicate is inheritable only in the child.
fn inherit_turn_lock(cmd: &mut Command) -> io::Result<()> {
    let lock = io::stdin().as_fd().try_clone_to_owned()?;
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(lock.as_raw_fd(), libc::F_SETFD, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(())
}

fn execute_cli(dir: &Path, row: &mut Value) -> io::Result<Outcome> {
    let stop = dir.join(format!("stop-{}", row["turn"].as_str().unwrap()));
    if stop.exists() {
        return Ok(Outcome::Stopped);
    }
    let home = PathBuf::from(env::var_os("FAST_AGENT_HOME").unwrap());
    let cwd = PathBuf::from(row["info"]["cwd"].as_str().unwrap());
    // FastAgent persists the canonical workspace path.
    let cwd = fs::canonicalize(&cwd).unwrap_or(cwd);
    let cwd = cwd.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    let spec = row["info"]["model"].as_str().unwrap().to_owned();
    let correlation = session::marker(row["turn"].as_str().unwrap());
    let attempt = recovery_attempts(row);
    if attempt != 0 && row["nativeId"].is_null() {
        if let Some(id) = session::find(&home, cwd, &correlation, None) {
            row["nativeId"] = json!(id);
            atomic(&dir.join("session"), row)?;
        }
    }
    let previous = row["nativeId"]
        .as_str()
        .filter(|id| session::metadata(&home, id).is_some())
        .map(str::to_owned);
    row["nativeId"] = json!(previous);
    let task = row["messages"].as_array().unwrap().last().unwrap()["text"]
        .as_str()
        .unwrap();
    let text = if attempt == 0 {
        task.to_owned()
    } else {
        continuation(task, cwd, git_status(cwd).as_deref())
    };
    let text = if previous.is_none() {
        format!("{correlation}\n{text}")
    } else {
        text
    };
    // Non-JSON prompt files are templates with role and resource delimiters.
    let prompt = tempfile::Builder::new().suffix(".json").tempfile_in(dir)?;
    serde_json::to_writer(
        prompt.as_file(),
        &json!({"messages":[{"role":"user","content":{"type":"text","text":text}}]}),
    )?;
    let trajectory = dir.join(format!("trajectory-{}.json", uuid()?));
    let mut stderr = tempfile::tempfile_in(dir)?;
    let mut cmd = Command::new(env::var_os("FAST_AGENT_BIN").unwrap());
    crate::child_env::strip_owner_credentials(&mut cmd);
    cmd.env_remove(TASK)
        .current_dir(cwd)
        .args(["go", "--home"])
        .arg(&home)
        .args([
            "--workspace",
            cwd,
            "-x",
            "--quiet",
            "--model",
            spec.as_str(),
            "--trajectory-output",
        ])
        .arg(&trajectory)
        .arg("--prompt-file")
        .arg(prompt.path());
    if let Some(id) = previous.as_deref() {
        cmd.args(["--resume", id]);
    }
    inherit_turn_lock(&mut cmd)?;
    let host = session::hostname();
    let started = chrono::Utc::now();
    let mut last_scan = None;
    let mut child = match cmd
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr.try_clone()?)
        .spawn()
    {
        Ok(child) => child,
        // A recovery generation never started a CLI; this exact boundary
        // is not a failure of a running worker.
        Err(_) if attempt != 0 => {
            return Ok(Outcome::Failed(
                crate::error::FAST_AGENT_RESTART_UNAVAILABLE.into(),
            ));
        }
        Err(error) => return Err(error),
    };
    #[cfg(target_os = "linux")]
    {
        // Persist both identities in the same write so the replacement runner
        // can distinguish an orphan from a CLI whose supervisor is cleaning up.
        row["fastAgentSupervisor"] =
            json!(crate::process::capture_process(std::process::id(), "local").ok());
    }
    record_process(dir, row, &mut child)?;
    let pid = child.id();
    let mut discover = |force| {
        if row["nativeId"].is_null()
            && (force
                || last_scan.is_none_or(|at: Instant| at.elapsed() >= Duration::from_millis(250)))
        {
            last_scan = Some(Instant::now());
            if let Some(id) = session::find(
                &home,
                cwd,
                &correlation,
                host.as_deref().map(|h| (pid, started, h)),
            ) {
                row["nativeId"] = json!(id);
                if atomic(&dir.join("session"), row).is_err() {
                    row["nativeId"] = Value::Null;
                }
            }
        }
    };
    let status = supervise(&mut child, &stop, &mut discover)?;
    let trace = load(&trajectory).unwrap_or_default();
    let _ = fs::remove_file(trajectory);
    let expected = row["nativeId"].as_str();
    let native = native_id(&trace, expected).and_then(|id| {
        let meta = session::metadata(&home, &id)?;
        Some((id, meta))
    });
    let verified = native.is_some();
    if let Some((id, session)) = native {
        if let Some(mut record) = usage(&trace, &session, spec.as_str()) {
            record["timestamp"] = json!(now());
            if let Ok(mut file) = File::options()
                .append(true)
                .create(true)
                .open(dir.join("usage.jsonl"))
            {
                let _ = writeln!(file, "{record}");
            }
        }
        row["nativeId"] = json!(id);
    }
    if stop.exists() {
        return Ok(Outcome::Stopped);
    }
    if ended(Outcome::Unknown, status) == Outcome::Cut {
        return Ok(Outcome::Cut);
    }
    if status.success()
        && let Some(answer) = trajectory_answer(&trace)
    {
        return Ok(if verified {
            Outcome::Answer(answer)
        } else {
            Outcome::Unknown
        });
    }
    let start = stderr.metadata()?.len().saturating_sub(8192);
    stderr.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    stderr.read_to_end(&mut bytes)?;
    let tail = String::from_utf8_lossy(&bytes);
    Ok(failure(if start == 0 {
        &tail
    } else {
        tail.split_once('\n').map_or("", |(_, s)| s)
    }))
}

#[test]
fn retry_and_continuation_preserve_the_original_task() {
    let line = continuation(
        "original task",
        "/same/worktree",
        Some("## main\n M src/lib.rs"),
    );
    assert!(line.starts_with("Your turn was cut off"));
    assert!(line.contains("/same/worktree; ## main;  M src/lib.rs"));
    assert!(continuation("task", "/work", None).contains("git status unavailable"));
    assert!(line.ends_with("Original task:\noriginal task"));
    let failure = || Outcome::Failed("unavailable".into());
    assert_eq!(retry_recovery(0, failure()), failure());
    assert_eq!(retry_recovery(1, failure()), Outcome::Cut);
    assert_eq!(retry_recovery(2, failure()), failure());
    assert_eq!(
        retry_recovery(1, Outcome::Quota(None)),
        Outcome::Quota(None)
    );
}

#[test]
fn failure_uses_the_error_after_the_last_retry() {
    let retry = "▲ Provider Error: 429 Too Many Requests\n⟳ Retrying in 2s... (Attempt 1/3)";
    for (tail, expected) in [
        ("worker crashed", Outcome::Failed("worker crashed".into())),
        (
            "▲ Provider error: 429 — retrying in 1s (attempt 2/3)\r\nconnection lost",
            Outcome::Failed("connection lost".into()),
        ),
        ("429 Too Many Requests", Outcome::Quota(None)),
        ("", Outcome::Failed("FastAgent returned no answer".into())),
    ] {
        assert_eq!(failure(&format!("{retry}\n{tail}")), expected);
    }
}

#[test]
fn trajectory_answer_reads_only_the_last_agent_step_of_this_turn() {
    let user = json!({"source":"user","message":"task"});
    let agent = |message: Value| json!({"source":"agent","message":message});
    let prior = agent(json!("old answer"));
    let system = json!({"source":"system","message":"export"});
    for (steps, expected) in [
        (json!([prior, user]), None),
        (json!([user, prior, agent(json!("  "))]), None),
        (
            json!([user, prior, agent(json!("  final answer\n")), system]),
            Some("  final answer"),
        ),
        (
            json!([user, agent(json!([
                {"type":"text","text":"first"},
                {"type":"image","source":{"path":"screenshot.png","media_type":"image/png"}},
                {"type":"text","text":"second"}
            ]))]),
            Some("first\nsecond"),
        ),
        (Value::Null, None),
    ] {
        assert_eq!(
            trajectory_answer(&json!({"steps":steps})).as_deref(),
            expected
        );
    }
}

#[test]
fn reject_cross_session_or_unsafe_ids() {
    for id in ["", "../evil", "-x", "different"] {
        assert!(native_id(&json!({"session_id":id}), Some("native-one")).is_none());
    }
    assert_eq!(failure("429 Too Many Requests"), Outcome::Quota(None));
    assert_eq!(
        failure("api_key=private\ncrash"),
        Outcome::Failed("[redacted]\ncrash".into())
    );
}
