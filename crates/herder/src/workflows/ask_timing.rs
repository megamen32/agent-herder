use super::*;

pub(crate) type SlotKey = (String, String);

#[derive(Default)]
pub(crate) struct ModelSlots {
    pub(crate) limits: BTreeMap<SlotKey, usize>,
}

impl ModelSlots {
    pub(crate) fn maximum() -> usize {
        std::env::var("AGENT_HERDER_WORKFLOW_MODEL_SLOTS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|limit| *limit > 0)
            .unwrap_or(8)
    }

    pub(crate) fn feedback(&mut self, key: SlotKey, max: usize, throttled: bool) {
        let limit = self.limits.entry(key).or_insert(max);
        *limit = if throttled {
            (*limit / 2).max(1)
        } else {
            limit.saturating_add(1).min(max)
        };
    }
}

pub(crate) fn slot_key(call: &PendingCall, host: &WorkflowHost) -> SlotKey {
    (
        call.args["instance"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(&host.instance_ref)
            .to_owned(),
        call.args["model"].as_str().unwrap_or_default().to_owned(),
    )
}

pub(crate) fn wall_timeout(call: &PendingCall, dispatch: &Value) -> Option<String> {
    let max = call.args["max_ms"].as_u64()?;
    let started = dispatch["started_at"]
        .as_u64()
        .or_else(|| dispatch["dispatched_at"].as_u64())?;
    (unix_ms() >= started.saturating_add(max))
        .then(|| format!("wall clock limit: ask reached {max} ms"))
}

pub(crate) fn idle_delivery_pending(dispatch: &Value) -> bool {
    // Older runs marked the probe without recording its deterministic request key.
    dispatch["idle_probe"] == true
        && dispatch
            .get("idle_delivery_key")
            .is_none_or(Value::is_string)
}

pub(crate) fn delivery_receipt_deadline(call: &PendingCall, dispatch: &Value) -> Option<u64> {
    // A correction may already have opened T2. Keep its slot until we can
    // reconcile the exact turn and, on expiry, stop it before releasing it.
    if dispatch["schema_attempts"].as_u64().unwrap_or(0) > 0 {
        return None;
    }
    let dispatched = dispatch["dispatched_at"].as_u64()?;
    let deadline = dispatched.saturating_add(call.args["timeout_ms"].as_u64().unwrap_or(30_000));
    let started = dispatch["started_at"].as_u64().unwrap_or(dispatched);
    Some(
        call.args["max_ms"]
            .as_u64()
            .map_or(deadline, |max| deadline.min(started.saturating_add(max))),
    )
}

pub(crate) fn ask_timeout(call: &PendingCall, dispatch: &Value) -> Option<String> {
    if let Some(error) = wall_timeout(call, dispatch) {
        return Some(error);
    }
    // A child question parked at the leader or the human pauses the idle clock.
    if dispatch["question"].is_object() {
        return None;
    }
    let now = unix_ms();
    let idle = call.args["timeout_ms"].as_u64()?;
    let activity = dispatch["last_activity_at"]
        .as_u64()
        .or_else(|| dispatch["dispatched_at"].as_u64())?;
    (now >= activity.saturating_add(idle))
        .then(|| format!("idle timeout: no child activity for {idle} ms"))
}

pub(crate) fn is_question(text: &str) -> bool {
    text.trim_end().ends_with('?')
}

/// Inspect the exact, latest native turn and retain its item stream as the idle cursor.
pub fn codex_ask_observation(
    thread: &Value,
    turn_id: Option<&str>,
    last_message_id: Option<&str>,
) -> AskObservation {
    let Some(turn) = thread["turns"].as_array().and_then(|turns| turns.last()) else {
        return AskObservation::default();
    };
    if turn_id.is_some_and(|id| turn["id"] != id) {
        return AskObservation::default();
    }
    let items = turn["items"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let tail = items
        .iter()
        .rev()
        .find(|item| !matches!(item["type"].as_str(), Some("reasoning" | "plan")));
    let outcome = match turn["status"].as_str() {
        Some("failed") => {
            let error = &turn["error"];
            let mut safe = crate::application::provider_failure::describe(error);
            // The generic failure projection calls every 429 quota. The workflow
            // requires explicit exhaustion evidence before leaving the route.
            safe.as_object_mut()
                .expect("provider failure is an object")
                .remove("cause");
            if let Some(reset) = quota_reset_ms(&error.to_string()) {
                safe["reset_at_ms"] = json!(reset);
            }
            Err(format!("Codex turn reported an error: {safe}"))
        }
        Some("interrupted") => Err("child turn was interrupted".into()),
        Some("completed") => Ok(tail.and_then(|item| {
            if item["type"] != "agentMessage"
                || !matches!(item["phase"].as_str(), Some("final_answer") | None)
                || item["delivery"] == "async"
                || item["questions"]
                    .as_array()
                    .is_some_and(|questions| !questions.is_empty())
            {
                return None;
            }
            let text = item["text"].as_str()?.trim();
            if text.is_empty() || is_question(text) {
                return None;
            }
            take_unseen_completion(last_message_id, item["id"].as_str()?, Some(text.to_owned()))
        })),
        _ => Ok(None),
    };
    AskObservation {
        activity: Some(digest(turn.to_string().as_bytes())),
        terminal_turn: matches!(
            turn["status"].as_str(),
            Some("completed" | "failed" | "interrupted")
        ),
        last_assistant: items.iter().rev().find_map(|item| {
            (item["type"] == "agentMessage")
                .then(|| item["text"].as_str())
                .flatten()
                .map(str::to_owned)
        }),
        outcome,
        read_error: None,
    }
}
