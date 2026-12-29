//! FastAgent as a coding worker: the shared durable runner starts one `go` per turn.
use crate::adapters::claude::worker::{
    Driver, Outcome, TASK, atomic, ended, now, prompt, record_process, serve_driver, supervise, uuid,
};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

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
        resume_error: |row| {
            if !row["nativeId"].is_string() {
                Some(
                    "Interrupted before FastAgent confirmed a native session; task was not replayed",
                )
            } else if row["process"].is_null() {
                Some("FastAgent process identity unavailable; cannot safely resume")
            } else {
                None
            }
        },
        execute,
    };
    serve_driver(&driver, "", None)
}

fn native_id(trace: &Value, previous: Option<&str>) -> Option<String> {
    let id = trace["session_id"].as_str()?;
    (!id.is_empty()
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        && previous.is_none_or(|old| old == id))
    .then(|| id.to_owned())
}

const MARKER_PREFIX: &str = "<!-- herder-fast-agent-turn:";

fn marker(turn: &str) -> String {
    format!("{MARKER_PREFIX}{turn} -->")
}

/// A session is ours only when Fast Agent persisted both our correlation marker
/// and the workspace.  The marker is deliberately in the first 200 characters,
/// Fast Agent's persisted metadata limit.
fn session_candidate(meta: &Value, cwd: &str, marker: &str, previous: Option<&str>) -> Option<String> {
    let id = meta["session_id"].as_str()?;
    if id.is_empty()
        || id.starts_with('-')
        || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        || previous.is_some_and(|old| old != id)
        || meta["continuation"]["cwd"].as_str() != Some(cwd)
        || !meta["metadata"]["last_user_prompt"].as_str().is_some_and(|prompt| prompt.contains(marker))
    {
        return None;
    }
    Some(id.to_owned())
}

fn new_folders(before: &[String], current: &[String]) -> Vec<String> {
    current.iter()
        .filter(|folder| !before.iter().any(|old| old == *folder))
        .cloned()
        .collect()
}

fn session_folders(home: &Path) -> Vec<String> {
    fs::read_dir(home.join("sessions"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_type().ok().filter(|kind| kind.is_dir()).map(|_| entry.file_name().to_string_lossy().into_owned()))
        .collect()
}

fn one_session(ids: &[String]) -> Option<String> {
    (ids.len() == 1).then(|| ids[0].clone())
}

fn find_session(home: &Path, cwd: &str, marker: &str, folders: &[String]) -> Option<String> {
    let ids = folders.iter().filter_map(|folder| {
        let meta = load(&home.join("sessions").join(folder).join("session.json")).ok()?;
        session_candidate(&meta, cwd, marker, None)
    }).collect::<Vec<_>>();
    one_session(&ids)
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
    Ok(serde_json::from_reader(File::open(path)?)?)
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
    let cwd = row["info"]["cwd"].as_str().unwrap().to_owned();
    let spec = row["info"]["model"].as_str().unwrap().to_owned();
    let previous = row["nativeId"].as_str().map(str::to_owned);
    let text = prompt(row).to_owned();
    let correlation = marker(row["turn"].as_str().unwrap());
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
    let mut stdout = tempfile::tempfile_in(dir)?;
    let mut stderr = tempfile::tempfile_in(dir)?;
    let mut cmd = Command::new(env::var_os("FAST_AGENT_BIN").unwrap());
    crate::child_env::strip_owner_credentials(&mut cmd);
    cmd.env_remove(TASK)
        .current_dir(cwd.as_str())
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
    // A session folder created before this snapshot belongs to another turn.
    let mut known_folders = session_folders(&home);
    let mut last_scan = None;
    let mut child = cmd
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    record_process(dir, row, &mut child)?;
    let status = supervise(&mut child, &stop, || {
        if row["nativeId"].as_str().is_none()
            && last_scan.map_or(true, |at: Instant| at.elapsed() >= Duration::from_millis(500))
        {
            let current = session_folders(&home);
            let new = new_folders(&known_folders, &current);
            known_folders = current;
            last_scan = Some(Instant::now());
            if let Some(id) = find_session(&home, &cwd, &correlation, &new) {
                row["nativeId"] = json!(id);
                atomic(&dir.join("session"), row)?;
            }
        }
        Ok(())
    })?;
    stdout.rewind()?;
    let mut answer = String::new();
    stdout.read_to_string(&mut answer)?;
    let trace = load(&trajectory).unwrap_or_default();
    let _ = fs::remove_file(trajectory);
    let native = native_id(&trace, previous.as_deref()).and_then(|id| {
        let session = load(&home.join("sessions").join(&id).join("session.json")).ok()?;
        (session["session_id"] == id).then_some((id, session))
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
fn session_proof_requires_our_marker_and_workspace() {
    assert_eq!(new_folders(&["old".into()], &["old".into(), "new".into()]), vec!["new"]);
    assert_eq!(one_session(&["only".into()]), Some("only".into()));
    assert_eq!(one_session(&["a".into(), "b".into()]), None);
    assert_eq!(marker("turn-1"), "<!-- herder-fast-agent-turn:turn-1 -->");
    let good = json!({"session_id":"native-one","continuation":{"cwd":"/work"},
        "metadata":{"last_user_prompt":"<!-- marker --> task"}});
    assert_eq!(session_candidate(&good, "/work", "<!-- marker -->", None), Some("native-one".into()));
    for (cwd, prompt) in [("/other", "<!-- marker --> task"), ("/work", "other task")] {
        let mut candidate = good.clone();
        candidate["continuation"]["cwd"] = json!(cwd);
        candidate["metadata"]["last_user_prompt"] = json!(prompt);
        assert!(session_candidate(&candidate, "/work", "<!-- marker -->", None).is_none());
    }
    assert!(session_candidate(&good, "/work", "<!-- marker -->", Some("native-two")).is_none());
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
