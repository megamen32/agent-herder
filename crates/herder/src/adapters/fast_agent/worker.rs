//! FastAgent as a coding worker: the shared durable runner starts one `go` per turn.
use crate::adapters::claude::worker::{
    Driver, Outcome, TASK, ended, now, prompt, record_process, serve_driver, supervise, uuid,
};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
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

/// The provider a run of this model spends: a coding plan by its own name.
fn billed_to(spec: &str) -> &str {
    match spec.split_once('/') {
        _ if spec.starts_with("anthropic.") => "claude",
        Some((provider, _)) if provider.contains("-coding-plan") => provider,
        _ => "codex",
    }
}

/// Usage on a plan other than GPT or Claude is billed to that plan's provider,
/// as OpenCode names it, so limits and job costs go to the right account.
#[test]
fn a_coding_plan_keeps_its_own_provider_in_the_usage_record() {
    let trace = json!({"agent":{"model_name":"generic.glm-5.4"},"steps":[{"source":"user"}],
        "final_metrics":{"total_prompt_tokens":9,"total_cached_tokens":4,"total_completion_tokens":2}});
    for (spec, provider) in [
        ("zai-coding-plan-herder-glm-pro/glm-pro/glm-5.4", "zai-coding-plan-herder-glm-pro"),
        ("minimax-coding-plan/MiniMax-M4", "minimax-coding-plan"),
        ("opencodex/maha/gpt-6.2-sol-high", "codex"),
    ] {
        assert_eq!(usage(&trace, &Value::Null, spec).unwrap()["provider"], provider, "{spec}");
    }
    let record = usage(&trace, &Value::Null, "zai-coding-plan-herder-glm-pro/glm-pro/glm-5.4").unwrap();
    assert_eq!(record["modelUsage"]["glm-5.4"]["inputTokens"], 5);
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
        .filter(|(p, _)| matches!(*p, "anthropic" | "responses" | "openai" | "generic"))
        .map_or(model, |(_, m)| m);
    let provider = billed_to(spec);
    Some(
        json!({"type":"result","provider":provider,"calls":calls.max(1),"modelUsage":{(model):{"inputTokens":prompt.saturating_sub(cached),"cacheReadInputTokens":cached,"outputTokens":output}}}),
    )
}

/// Where OpenCode keeps the key of a coding plan.
#[derive(Debug, PartialEq)]
enum KeyAt {
    /// A file in OpenCode's config folder, one per account.
    File(String),
    /// The database of OpenCode, by the provider's name.
    Database(&'static str),
}

/// The variable a model overlay reads its key from, for a model of a coding plan.
fn plan_key(spec: &str) -> Option<(String, KeyAt)> {
    let (provider, model) = spec.split_once('/')?;
    if provider == "minimax-coding-plan" {
        return Some(("HERDER_MINIMAX_API_KEY".into(), KeyAt::Database("minimax")));
    }
    let account = provider.strip_prefix("zai-coding-plan-herder-")?;
    let plain = !account.is_empty()
        && account.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    (plain && model.split('/').next() == Some(account)).then(|| {
        let name = account.to_ascii_uppercase().replace('-', "_");
        (format!("HERDER_{name}_API_KEY"), KeyAt::File(format!("{account}.key")))
    })
}

#[test]
fn only_a_coding_plan_model_asks_for_a_key() {
    assert_eq!(
        plan_key("zai-coding-plan-herder-side-two/side-two/glm-x"),
        Some(("HERDER_SIDE_TWO_API_KEY".into(), KeyAt::File("side-two.key".into())))
    );
    assert_eq!(
        plan_key("minimax-coding-plan/Model-1"),
        Some(("HERDER_MINIMAX_API_KEY".into(), KeyAt::Database("minimax")))
    );
    for spec in ["opencodex/side/gpt-x", "zai-coding-plan-herder-../../glm-x", "zai-coding-plan-herder-a/b/glm-x", "glm-x"] {
        assert_eq!(plan_key(spec), None, "{spec}");
    }
}

fn read_key(at: &KeyAt) -> Option<String> {
    let key = match at {
        KeyAt::File(name) => {
            let home = PathBuf::from(env::var_os("HOME")?);
            fs::read_to_string(home.join(".config/opencode").join(name)).ok()?
        }
        KeyAt::Database(provider) => {
            crate::adapters::opencode_auth::read(provider, |path| fs::read(path).ok())?
        }
    };
    Some(key.trim().to_owned()).filter(|key| !key.is_empty())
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
    let stop = dir.join(format!("stop-{}", row["turn"].as_str().unwrap()));
    if stop.exists() {
        return Ok(Outcome::Stopped);
    }
    let home = PathBuf::from(env::var_os("FAST_AGENT_HOME").unwrap());
    let cwd = row["info"]["cwd"].as_str().unwrap();
    let spec = row["info"]["model"].as_str().unwrap();
    let previous = row["nativeId"].as_str();
    let text = prompt(row, false);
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
        .arg("--prompt-file")
        .arg(prompt.path());
    if let Some(id) = previous {
        cmd.args(["--resume", id]);
    }
    // Only this run, and only the plan it asks for.
    if let Some((variable, at)) = plan_key(spec) {
        let Some(key) = read_key(&at) else {
            return Ok(Outcome::Failed(
                "OpenCode keeps no key for this coding plan on this machine".into(),
            ));
        };
        cmd.env(variable, key);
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
    let _ = fs::remove_file(trajectory);
    let native = native_id(&trace, previous).and_then(|id| {
        let session = load(&home.join("sessions").join(&id).join("session.json")).ok()?;
        (session["session_id"] == id).then_some((id, session))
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
    for id in ["", "../evil", "-x", "different"] {
        assert!(native_id(&json!({"session_id":id}), Some("native-one")).is_none());
    }
    assert_eq!(failure("429 Too Many Requests"), Outcome::Quota(None));
    assert_eq!(
        failure("api_key=private\ncrash"),
        Outcome::Failed("[redacted]\ncrash".into())
    );
}
