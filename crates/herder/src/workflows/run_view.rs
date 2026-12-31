use super::*;

/// A continuation can only address a child when the run has a single destination.
pub(super) fn only_child<'a>(result: Option<&'a Value>, metadata: Option<&'a Value>) -> Option<&'a str> {
    let mut children = metadata.into_iter().chain(result)
        .filter_map(|v| v["dispatch"].as_object()).flat_map(|d| d.values())
        .filter_map(|call| call["session_ref"].as_str());
    let first = children.next()?;
    children.all(|child| child == first).then_some(first)
}

/// The native ask of each named item in a batch, never someone else's child.
pub(super) fn named_ask_sessions(result: Option<&Value>, metadata: Option<&Value>) -> Value {
    // Retries have keys like `step:native-item#1@-/0:agent.ask:1:2`. Ignore
    // sessions that only got created, and prefer the most recent sent turn.
    let mut latest = std::collections::BTreeMap::new();
    for (key, call) in metadata.into_iter().chain(result)
        .filter_map(|value| value["dispatch"].as_object()).flatten()
    {
        let Some((name, effect)) = key.strip_prefix("step:").and_then(|key| key.split_once('#')) else { continue };
        if !name.starts_with("native-") { continue; }
        let Some((_, suffix)) = effect.split_once(":agent.ask") else { continue };
        let Some((session, sent)) = call["session_ref"].as_str().zip(call["dispatched_at"].as_u64()) else { continue };
        let mut attempt = suffix.split(':').skip(1).map(|part| part.parse::<u64>().unwrap_or_default());
        let rank = (sent, attempt.next().unwrap_or_default(), attempt.next().unwrap_or(1));
        let current = latest.entry(name).or_insert((rank, session));
        if rank >= current.0 { *current = (rank, session); }
    }
    Value::Object(latest.into_iter().map(|(name, (_, session))| (name.into(), json!(session))).collect())
}

#[test]
fn named_asks_do_not_mix_incidents_in_one_batch() {
    let row = json!({"dispatch":{
        "step:native-one#1@-/0:agent.ask":{"session_ref":"a","dispatched_at":1},
        "step:native-two#1@-/0:agent.ask":{"session_ref":"b","dispatched_at":1},
        "step:native-two#1@-/0:agent.ask:1:1":{"session_ref":"c","dispatched_at":1},
        "step:native-two#1@-/0:agent.ask:1:2":{"session_ref":"not-sent"},
        "step:classifier#1@-/0:agent.ask":{"session_ref":"x","dispatched_at":1},
        "4:agent.ask":{"session_ref":"y","dispatched_at":1}
    }});
    assert_eq!(named_ask_sessions(Some(&row), None), json!({"native-one":"a", "native-two":"c"}));
}

#[test]
fn only_one_distinct_child_can_be_resumed() {
    let row = |id| json!({"dispatch":{"ask":{"session_ref":id}}});
    assert_eq!(only_child(Some(&row("a")), None), Some("a"));
    assert_eq!(only_child(None, Some(&row("a"))), Some("a"));
    assert_eq!(only_child(Some(&row("a")), Some(&row("b"))), None);
}

pub(crate) fn session_ref_from_create_content(content: &Value) -> Option<(String, Option<String>)> {
    let content = content.get("create").unwrap_or(content);
    let session_ref = content.get("session_ref")?.as_str()?.to_owned();
    let native_session_id = content["address"]["native_session_id"]
        .as_str()
        .or_else(|| content["native_session_id"].as_str())
        .or_else(|| content["address"]["nativeSessionId"].as_str())
        .map(str::to_owned);
    Some((session_ref, native_session_id))
}

pub(crate) fn create_effect_is_none(content: &Value) -> bool {
    content.get("effect").and_then(Value::as_str) == Some("none")
}

pub(crate) fn create_error_text(content: &Value) -> Option<String> {
    let object = content.as_object()?;
    if workflows_core::provider_error::declared_sign_in_refusal(content) {
        return Some(workflows_core::provider_error::SIGN_IN_REFUSAL.into());
    }
    let code = object.get("code").and_then(Value::as_str);
    let message = object.get("message").and_then(Value::as_str);
    let correction = object.get("correction").and_then(Value::as_str);
    if code.is_none() && message.is_none() && correction.is_none() {
        return None;
    }
    Some(
        [
            code.map(|value| format!("code: {value}")),
            message.map(|value| format!("message: {value}")),
            correction.map(|value| format!("correction: {value}")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("; "),
    )
}

pub(crate) fn signed_finding(job: &JobRecord) -> bool {
    job.kind == "workflow" && job.request_key.starts_with("coderabbit-fix:github:")
}

pub(crate) fn unstarted_finding(job: &JobRecord) -> bool {
    let metadata = job.metadata.as_ref().unwrap_or(&Value::Null);
    signed_finding(job)
        && (metadata["queued_source"].is_string()
            || (metadata["isolated_policy"].is_string()
                && metadata["native_repair_started"] != true))
}

pub(crate) fn publication_pending(job: &JobRecord) -> bool {
    job.metadata
        .as_ref()
        .is_some_and(|metadata| metadata["publication_pending"].is_object())
}

pub(crate) fn repair_worker(job: &JobRecord) -> Option<(&str, &str)> {
    let worker = job.metadata.as_ref()?.get("repair_worker")?;
    Some((
        worker["native_session_id"].as_str()?,
        worker["key"].as_str()?,
    ))
}

pub(crate) fn worktree_identity(path: &Value) -> Option<String> {
    let path = Path::new(path.as_str()?);
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_dir() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(format!("{}:{}", metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    {
        Some(path.canonicalize().ok()?.to_string_lossy().into_owned())
    }
}

pub(crate) fn same_repair_scope(job: &JobRecord, candidate: &Value) -> bool {
    if job.kind != "workflow" || !job.request_key.starts_with("coderabbit-fix:") {
        return false;
    }
    let existing = job.metadata.as_ref().unwrap_or(&Value::Null);
    let same_repo = existing["github"]["repository_id"]
        .as_u64()
        .is_some_and(|id| Some(id) == candidate["github"]["repository_id"].as_u64())
        || existing["args"]["repo"]
            .as_str()
            .zip(candidate["args"]["repo"].as_str())
            .is_some_and(|(left, right)| left.eq_ignore_ascii_case(right));
    let number = |value: &Value| value.as_u64().or_else(|| value.as_str()?.parse().ok());
    let same_pr = same_repo
        && number(&existing["args"]["pr"])
            .is_some_and(|pr| Some(pr) == number(&candidate["args"]["pr"]));
    let same_named_worktree = existing["args"]["worktree"]
        .as_str()
        .is_some_and(|path| Some(path) == candidate["args"]["worktree"].as_str());
    let identity = |metadata: &Value| {
        metadata["worktree_identity"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| worktree_identity(&metadata["args"]["worktree"]))
    };
    same_pr
        || same_named_worktree
        || identity(existing).is_some_and(|id| Some(id) == identity(candidate))
}

pub(crate) fn repair_conflicts(job: &JobRecord, candidate: &Value, automatic: bool) -> bool {
    (!automatic || job.state != JobState::Queued || !signed_finding(job))
        && same_repair_scope(job, candidate)
        && (!job.state.terminal()
            || (job.state == JobState::Interrupted && job.result.is_some())
            || publication_pending(job)
            || repair_worker(job).is_some())
}

/// Only questions which the existing answer route can actually resolve.
fn human_questions(job: &JobRecord) -> Vec<Value> {
    if job.state != JobState::Waiting { return Vec::new(); }
    let Some(result) = job.result.as_ref() else { return Vec::new(); };
    let Some(pending) = result["pending"].as_array() else { return Vec::new(); };
    let Some(dispatch) = result["dispatch"].as_object() else { return Vec::new(); };
    dispatch.iter().filter_map(|(key,child)| {
        let q = &child["question"];
        if q["state"] != "human" || !pending.iter().any(|call| call["key"] == key.as_str())
            || result["journal"].get(key).is_some() { return None; }
        let id = q["id"].as_str().filter(|v| !v.is_empty())?;
        let text = q["text"].as_str().filter(|v| !v.trim().is_empty())?;
        let options: Vec<_> = q["options"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let mut row=json!({"question_id":id,"question":text,"options":options,"native_form":q["form"].is_object()});
        if let (Some(session),Some(form))=(child["native_session_id"].as_str(),q["form"]["id"].as_str()) {
            use sha2::{Digest,Sha256};
            row["form_key"]=json!(Sha256::digest(json!([session,form]).to_string()).iter().map(|b|format!("{b:02x}")).collect::<String>());
        }
        Some(row)
    }).collect()
}

fn model_answers(saved: &Value) -> Vec<Value> {
    saved["dispatch"].as_object().into_iter().flatten().filter_map(|(key, ask)| {
        let actual = ask["actual_model"].as_str()?;
        Some(json!({"ask":key,"requested_model":ask["model"],"actual_model":actual}))
    }).collect()
}

#[test]
fn the_run_exposes_actual_and_requested_models_without_exposing_dispatch() {
    assert_eq!(
        model_answers(&json!({"dispatch":{
            "first":{"model":"opencode/deepseek","actual_model":"zai/glm","prompt":"private"},
            "waiting":{"model":"opencode/deepseek"}
        }})),
        vec![json!({"ask":"first","requested_model":"opencode/deepseek","actual_model":"zai/glm"})],
    );
}

pub(crate) fn run_view(job: &JobRecord) -> Value {
    let project = |value: &Value, keys: &[&str]| -> Value {
        value.as_object().map_or(Value::Null, |object| {
            Value::Object(
                keys.iter()
                    .filter_map(|&key| object.get(key).map(|value| (key.to_owned(), value.clone())))
                    .collect(),
            )
        })
    };
    let result = if job.state == JobState::Completed {
        // Completed results are workflow output rather than a replay snapshot.
        job.result.clone().unwrap_or(Value::Null)
    } else {
        job.result.as_ref().map_or(Value::Null, |result| {
            project(result, &["pending", "due_at", "cpu_ms"])
        })
    };
    let metadata = job.metadata.as_ref().map_or(Value::Null, |metadata| {
        project(
            metadata,
            &[
                "workflow",
                "workflow_name",
                "definition_revision",
                "events",
                "args",
                "pending",
                "due_at",
                "armed_waits",
                "cpu_ms",
                "cpu_limit_ms",
                "requested_cpu_limit_ms",
            ],
        )
    });
    let mut value = json!({
        "id": job.id, "kind": job.kind, "request_key": job.request_key, "state": job.state,
        "created_at_ms": job.created_at_ms, "updated_at_ms": job.updated_at_ms,
        "owner_session_id": job.owner_session_id, "progress": job.progress,
        "status_message": job.status_message, "result": result, "metadata": metadata,
        "human_questions": human_questions(job),
        "model_answers": model_answers(if job.state.terminal() {
            job.metadata.as_ref().filter(|v| v["dispatch"].is_object()).or(job.result.as_ref())
        } else { job.result.as_ref() }.unwrap_or(&Value::Null)),
        "error": job.error,
    });
    redact_sensitive_json(&mut value, None);
    value
}

pub(crate) fn redact_sensitive_json(value: &mut Value, parent: Option<&str>) {
    match value {
        Value::Array(values) => {
            for value in values {
                redact_sensitive_json(value, parent);
            }
        }
        Value::Object(object) => {
            if object.get("kind").and_then(Value::as_str) == Some("http")
                && let Some(args) = object.get_mut("args")
            {
                *args = json!("[REDACTED]");
            }
            if object.get("kind").and_then(Value::as_str) == Some("state.set")
                && let Some(args) = object.get_mut("args").and_then(Value::as_object_mut)
                && args.get("secret").and_then(Value::as_bool) == Some(true)
                && let Some(value) = args.get_mut("value")
            {
                *value = json!("[REDACTED]");
            }
            if matches!(parent, Some("cookies")) {
                for value in object.values_mut() {
                    *value = json!("[REDACTED]");
                }
                return;
            }
            for (key, value) in object {
                if matches!(key.as_str(), "secretRef" | "secret_ref") {
                    continue;
                }
                let normalized = key.to_ascii_lowercase().replace('-', "_");
                if normalized.contains("password")
                    || normalized.contains("authorization")
                    || normalized.contains("api_key")
                    || normalized.ends_with("_token")
                    || normalized == "token"
                    || normalized.ends_with("_secret")
                    || (parent == Some("headers") && sensitive_header(key))
                {
                    *value = json!("[REDACTED]");
                } else {
                    redact_sensitive_json(value, Some(key));
                }
            }
        }
        _ => {}
    }
}
