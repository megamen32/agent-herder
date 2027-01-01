//! FastAgent as a coding worker: the shared durable runner starts one `go` per turn.
use crate::adapters::claude::worker::{
    ended, now, prompt, record_process, serve_driver, supervise, Driver, Outcome, TASK,
};
use serde_json::{json, Value};
use std::{
    borrow::Cow,
    env,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

mod capture;

pub const HARNESS: &str = "fast-agent";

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
        resume_error: capture::prepare_resume,
        execute,
    };
    serve_driver(&driver, "", None)
}

fn native_id(trace: &Value, previous: Option<&str>) -> Option<String> {
    let id = trace["session_id"].as_str()?;
    (id.len() <= 128
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric)
        // These are selectors in the CLI, not exact session identities.
        && id != "latest"
        && !id.bytes().all(|b| b.is_ascii_digit())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        && previous.is_none_or(|old| old == id))
    .then(|| id.to_owned())
}

fn failure(stderr: &str) -> Outcome {
    let lower = stderr.to_ascii_lowercase();
    if [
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
    {
        return Outcome::Quota(None);
    }
    let mut lines = stderr
        .lines()
        .rev()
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
    let text: String = lines.join("\n").chars().take(1024).collect();
    let first = text.lines().next().unwrap_or_default();
    Outcome::Failed(if text.is_empty() {
        "FastAgent returned no answer".into()
    } else if first.strip_prefix("Error: ").unwrap_or(first) == crate::error::FAST_AGENT_INTERRUPTED
    {
        // Only durable recovery may publish this reason, not the CLI's stderr.
        format!("FastAgent CLI reported: {text}")
    } else {
        text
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

fn turn_prompt(row: &Value) -> Cow<'_, str> {
    let brief = prompt(row, true);
    if row["resumed"] != true {
        return brief.into();
    }
    // A native session can be created before the first prompt is checkpointed.
    // Carry the brief as context, not as a request to repeat its effects.
    format!(
        "{} Inspect the existing worktree and receipts before repeating any action.\n\nOriginal brief:\n{brief}",
        prompt(row, false)
    )
    .into()
}

#[test]
fn a_resumed_first_turn_keeps_its_brief_even_before_native_history_exists() {
    let mut row = json!({"messages":[{"text":"do the work"}]});
    assert_eq!(turn_prompt(&row), "do the work");
    row["resumed"] = json!(true);
    let continuation = turn_prompt(&row);
    assert!(continuation.starts_with("Your turn was cut off"));
    assert!(continuation.ends_with("Original brief:\ndo the work"));
}

fn execute(
    dir: &Path,
    row: &mut Value,
    _mode: &str,
    _owner: Option<crate::adapters::claude::owner_ipc::ChildChannel>,
) -> io::Result<Outcome> {
    let stop = dir.join(format!("stop-{}", row["turn"].as_str().unwrap()));
    if stop.exists() {
        return Ok(Outcome::Stopped);
    }
    let home = PathBuf::from(env::var_os("FAST_AGENT_HOME").unwrap());
    let previous = native_id(&json!({"session_id":row["nativeId"]}), None);
    if row["nativeId"].is_string()
        && previous
            .as_deref()
            .and_then(|id| capture::verified_session(&home, id))
            .is_none()
    {
        return Ok(Outcome::Failed(
            "FastAgent native session unavailable for explicit resume".into(),
        ));
    }
    let previous = previous.as_deref();
    let capture = capture::begin(dir, row)?;
    let cwd = row["info"]["cwd"].as_str().unwrap();
    let spec = row["info"]["model"].as_str().unwrap();
    let text = turn_prompt(row);
    // Non-JSON prompt files are templates with role and resource delimiters.
    let prompt = tempfile::Builder::new().suffix(".json").tempfile_in(dir)?;
    serde_json::to_writer(
        prompt.as_file(),
        &json!({"messages":[{"role":"user","content":{"type":"text","text":text}}]}),
    )?;
    let trajectory = capture.path().join("trajectory.json");
    let mut stdout = tempfile::tempfile_in(dir)?;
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
            spec,
            "--trajectory-output",
        ])
        .arg(&trajectory)
        .arg("--atif2-output")
        .arg(capture.path().join(capture::ATIF))
        .arg("--atif2-exclude-tool-errors")
        .arg("--prompt-file")
        .arg(prompt.path());
    if let Some(id) = previous {
        cmd.args(["--resume", id]);
    }
    let mut child = cmd
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    record_process(dir, row, &mut child)?;
    let status = supervise(&mut child, &stop)?;
    stdout.rewind()?;
    let mut answer = String::new();
    stdout.read_to_string(&mut answer)?;
    let trace = load(&trajectory).unwrap_or_default();
    let native = native_id(&trace, previous).and_then(|id| {
        let session = capture::verified_session(&home, &id)?;
        Some((id, session))
    });
    let verified = native.is_some();
    if let Some((id, session)) = native {
        if let Some(mut record) = usage(&trace, &session, spec) {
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
        // If only the CLI was hit and the helper still exits normally, retain
        // the same evidence a killed helper would leave on disk.
        let _ = capture.keep();
        return Ok(Outcome::Cut);
    }
    if !status.success() || answer.trim().is_empty() {
        let start = stderr.metadata()?.len().saturating_sub(8192);
        stderr.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes)?;
        let tail = String::from_utf8_lossy(&bytes);
        return Ok(failure(if start == 0 {
            &tail
        } else {
            tail.split_once('\n').map_or("", |(_, s)| s)
        }));
    }
    Ok(if verified {
        Outcome::Answer(answer.trim_end().into())
    } else {
        Outcome::Unknown
    })
}

#[test]
fn reject_cross_session_or_unsafe_ids() {
    for id in ["", "../evil", "-x", "latest", "__latest__", "1"] {
        assert!(native_id(&json!({"session_id":id}), None).is_none());
    }
    assert!(native_id(&json!({"session_id":"native-two"}), Some("native-one")).is_none());
    assert_eq!(
        native_id(&json!({"session_id":"native-one"}), None).as_deref(),
        Some("native-one")
    );
    assert_eq!(failure("429 Too Many Requests"), Outcome::Quota(None));
    let interrupted = crate::error::FAST_AGENT_INTERRUPTED;
    assert_eq!(
        failure(interrupted),
        Outcome::Failed(format!("FastAgent CLI reported: {interrupted}"))
    );
    assert_eq!(
        failure("api_key=private\ncrash"),
        Outcome::Failed("[redacted]\ncrash".into())
    );
}
