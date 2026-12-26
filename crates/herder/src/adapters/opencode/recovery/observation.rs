use super::*;

pub(super) fn derive_observation(
    session: Session,
    recent: &[Value],
    switched_from: Option<&ModelRef>,
) -> Option<Observation> {
    let busy = session.time.busy?;
    let running = session.time.idle.is_none_or(|idle| idle < busy);
    let model = session.model?;
    if session.project_id.is_empty()
        || session.parent_id.is_some()
        || session.fork.is_some()
        || session.revert.is_some()
        || crate::adapters::opencode::watchdog::archive_blocks_live_status(
            running,
            session.time.archived.is_some(),
        )
        || !Path::new(&session.location.directory).is_absolute()
        || busy == 0
        || session.time.created > busy
        || session.time.updated < session.time.created
        || !valid_model_component(&model.id)
        || !valid_model_component(&model.provider)
        || recent.len() > RECENT_LIMIT
    {
        return None;
    }
    if !stable_history(recent, &session.id) {
        return None;
    }
    let history = recent;
    let source = switched_from.unwrap_or(&model);
    let recent = if let Some(old) = switched_from {
        let (audit, tail) = recent.split_first()?;
        if audit["type"] != "model-switched"
            || valid_frame_time(audit)? < busy
            || !read_model(&audit["previous"])?.matches(old)
            || !read_model(&audit["model"])?.matches(&model)
        {
            return None;
        }
        tail
    } else {
        recent
    };
    let (input, turn_id, failure) = if running {
        if session.time.idle.is_none() && session.outcome.is_some()
            || session.outcome.as_deref() == Some("interrupted")
        {
            return None;
        }
        let (aborted, recent) = match recent {
            [step, tail @ ..] if step["type"] == "assistant" => (Some(step), tail),
            _ => (None, recent),
        };
        let (input, history) = recent.split_first()?;
        let input_at = valid_frame_time(input)?;
        if !recovery_input(input, &session.id) || input_at < busy {
            return None;
        }
        // SIGTERM can record an aborted step before the backend writes an idle
        // outcome. A completed native interrupt has its own terminal outcome.
        if let Some(step) = aborted {
            let created = valid_frame_time(step)?;
            let completed = step["time"]["completed"].as_u64()?;
            if step["finish"] != "error"
                || step["error"]["type"] != "aborted"
                || !step["content"].as_array()?.is_empty()
                || !step["snapshot"].is_null()
                || !step["time"]["firstToken"].is_null()
                || !step["time"]["streamed"].is_null()
                || !source.matches(&read_model(&step["model"])?)
                || created <= input_at
                || !(created..=session.time.updated).contains(&completed)
            {
                return None;
            }
        }
        if let Some(anchor) = history.first() {
            let bound_model = match anchor["type"].as_str()? {
                "model-switched" if valid_frame_time(anchor)? <= busy => {
                    read_model(&anchor["model"])?
                }
                "idle" if Some(valid_frame_time(anchor)?) == session.time.idle => {
                    let assistant = history.get(1)?;
                    if anchor["outcome"].as_str() != session.outcome.as_deref()
                        || assistant["type"] != "assistant"
                        || assistant["time"]["completed"].as_u64()? > valid_frame_time(anchor)?
                    {
                        return None;
                    }
                    read_model(&assistant["model"])?
                }
                _ => return None,
            };
            if !source.matches(&bound_model) {
                return None;
            }
        } else if session.time.idle.is_some() {
            return None;
        }
        // A first turn can use the model persisted at session creation. That
        // selection has no model-switched frame and there is no earlier idle.
        // The delivered user item identifies the same interrupted turn even
        // when shutdown added an empty aborted step to its history.
        (input, input["id"].as_str()?, RecoveryFailure::Interrupted)
    } else {
        let [idle, assistant, input, ..] = recent else {
            return None;
        };
        let idle_at = valid_frame_time(idle)?;
        if session.outcome.as_deref() != Some("failed")
            || idle["type"] != "idle"
            || idle["outcome"] != "failed"
            || Some(idle_at) != session.time.idle
            || assistant["type"] != "assistant"
            || assistant["finish"] != "error"
            || !source.matches(&read_model(&assistant["model"])?)
            || !recovery_input(input, &session.id)
            || valid_frame_time(input)? < busy
            || valid_frame_time(assistant)? <= valid_frame_time(input)?
            || !(valid_frame_time(assistant)?..=idle_at)
                .contains(&assistant["time"]["completed"].as_u64()?)
        {
            return None;
        }
        let error = &assistant["error"];
        let terminal_error = &idle["error"];
        if !error.is_object()
            || !terminal_error.is_object()
            || error.is_null()
            || error != terminal_error
        {
            return None;
        }
        let failure = typed_failure(error)?;
        if error["type"] == "provider.rate-limit" {
            let retry_after = error.get("retryAfterMs");
            if let Some(delay) = retry_after {
                let delay = delay.as_u64()?;
                // The terminal idle timestamp records the failure.
                let retry_at = idle_at.checked_add(delay)?;
                let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
                if now < Duration::from_millis(retry_at) {
                    return None;
                }
            }
        }
        (input, assistant["id"].as_str()?, failure)
    };
    let boundary = RecoveryBoundary {
        turn_id: turn_id.to_owned(),
        input_item_id: input["id"].as_str()?.to_owned(),
        cwd: session.location.directory,
        provider: source.provider.clone(),
        model: Some(source.id.clone()),
        started_at_ms: busy,
        last_work_at_ms: last_work_at_ms(history),
        failure,
        ancestors: Vec::new(),
    };
    Some(Observation {
        boundary,
        model,
        idle_at: session.time.idle,
        project_id: session.project_id,
    })
}

/// The newest human input, agent output or non-recovery wake in a newest-first history.
/// A recovery continuation and its empty failed answer are not work.
pub(super) fn last_work_at_ms(recent: &[Value]) -> Option<u64> {
    recent.iter().find_map(|row| {
        let worked = match row["type"].as_str()? {
            "user" => true,
            "assistant" => row["content"]
                .as_array()
                .is_some_and(|parts| !parts.is_empty()),
            "synthetic" => !row["metadata"]["agentHerderInputId"]
                .as_str()
                .is_some_and(|key| key.starts_with(KEY_PREFIX)),
            _ => false,
        };
        worked
            .then(|| {
                row["time"]["completed"]
                    .as_u64()
                    .or_else(|| row["time"]["created"].as_u64())
            })
            .flatten()
    })
}

pub(super) fn stable_history(recent: &[Value], sid: &str) -> bool {
    let mut last = u64::MAX;
    let mut ids = std::collections::BTreeSet::new();
    recent.iter().all(|row| {
        let Some(time) = valid_frame_time(row) else {
            return false;
        };
        let id = row["id"].as_str().unwrap_or_default();
        let ordered = time <= last;
        last = time;
        ordered
            && ids.insert(id)
            && row["type"].is_string()
            && row
                .get("sessionID")
                .is_none_or(|value| value.as_str() == Some(sid))
    })
}

pub(super) fn pure_user(row: &Value) -> bool {
    row["type"] == "user"
        && row["text"]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty())
        && ["files", "agents", "skills"]
            .iter()
            .all(|field| row[*field].is_null() || row[*field].as_array().is_some_and(Vec::is_empty))
}

// A delivered synthetic continuation is the input to its own failed turn.
// Only our session-bound, deterministic queue metadata can substitute for a user.
pub(crate) fn recovery_input(row: &Value, sid: &str) -> bool {
    if pure_user(row) {
        return true;
    }
    let Some(id) = row["id"].as_str() else {
        return false;
    };
    let Some(key) = row["metadata"]["agentHerderInputId"].as_str() else {
        return false;
    };
    row["type"] == "synthetic"
        && row["text"]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty())
        && row["description"] == DESCRIPTION
        && row
            .get("sessionID")
            .is_none_or(|value| value.as_str() == Some(sid))
        && scoped_metadata(&row["metadata"], sid, id, key)
}

pub(super) fn typed_failure(error: &Value) -> Option<RecoveryFailure> {
    if !error.is_object() || error.as_object()?.is_empty() {
        return None;
    }
    let kind = match error.get("type") {
        None => "",
        Some(value) => {
            let kind = value.as_str()?.trim();
            if kind.is_empty() {
                return None;
            }
            kind
        }
    };
    match (kind, error["status"].as_u64()) {
        ("provider.quota", Some(402 | 429)) => Some(RecoveryFailure::Quota),
        ("provider.internal" | "provider.error" | "system.error", Some(500..=599))
        | ("provider.timeout", Some(408 | 504))
        | ("provider.rate-limit", Some(429)) => Some(RecoveryFailure::Retryable),
        ("provider.auth", _) => Some(RecoveryFailure::Refused),
        (kind, status) if kind != "provider.rate-limit" && refused_status(status) => {
            Some(RecoveryFailure::Refused)
        }
        // Error type is optional in the pinned protocol. This function is
        // called only after matching native terminal failed frames were proved.
        ("", _) if error.get("type").is_none() => Some(RecoveryFailure::Retryable),
        // Preserve forward compatibility for future nonempty provider error
        // types, while malformed known types/statuses remain fail-closed.
        (other, _)
            if !other.is_empty()
                && !matches!(
                    other,
                    "provider.quota"
                        | "provider.rate-limit"
                        | "provider.internal"
                        | "provider.error"
                        | "system.error"
                        | "provider.timeout"
                ) =>
        {
            Some(RecoveryFailure::Retryable)
        }
        ("provider.rate-limit", Some(100..=599)) => Some(RecoveryFailure::Retryable),
        _ => None,
    }
}

pub(super) fn valid_frame_time(row: &Value) -> Option<u64> {
    let id = row["id"].as_str()?;
    if id.len() <= MAX_REQUEST_KEY_BYTES && valid_message_id(id) {
        row["time"]["created"].as_u64().filter(|time| *time != 0)
    } else {
        None
    }
}

pub(super) fn read_model(value: &Value) -> Option<ModelRef> {
    serde_json::from_value(value.clone()).ok()
}

pub(super) fn valid_model_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && !value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
}
