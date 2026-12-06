//! Update subsequent-turn defaults and confirm them from native settings events.
use super::*;
use crate::adapters::codex::read::CodexReadError;
use crate::domain::turn_settings::TurnSettings;

fn refusal(code: &str) -> Value {
    json!({"code":code,"effect":"none"})
}

fn advertises_fast_tier(info: &Value) -> bool {
    info["serviceTiers"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|v| matches!(v["id"].as_str(), Some("fast" | "priority")))
        || info["additionalSpeedTiers"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|v| matches!(v.as_str(), Some("fast" | "priority")))
}

impl CodexControl {
    pub fn current_settings(&self, target: &SessionAddress) -> Result<TurnSettings, SubmitError> {
        let refuse = || SubmitError::DefinitelyNotSent {
            reason: "Cannot verify the current Codex thread settings".into(),
        };
        if target.instance != self.instance {
            return Err(refuse());
        }
        let mut state = self.state.try_lock().map_err(|_| refuse())?;
        if let Some(initial) = state.initial_settings.get(&target.native_session_id) {
            return Ok(initial.clone());
        }
        let connection = &mut state.connection;
        let deadline = Instant::now() + self.timeout;
        let remaining = || deadline.saturating_duration_since(Instant::now());
        let id = &target.native_session_id;
        let mut read = connection
            .request(
                "thread/read",
                json!({"threadId":id,"includeTurns":false}),
                remaining(),
            )
            .map_err(|_| refuse())?;
        if read["thread"]["id"] != *id {
            return Err(refuse());
        }
        // thread/read can omit the tier. Obtain the same loaded-thread snapshot
        // as session_settings, preserving the provider. Never cold-resume a thread.
        if read.get("serviceTier").is_none()
            && read["thread"].get("serviceTier").is_none()
            && let Some(provider) = read["thread"]["modelProvider"].as_str()
        {
            let mut cursor = Value::Null;
            let mut seen = HashSet::new();
            loop {
                let page = connection
                    .request(
                        "thread/loaded/list",
                        json!({"limit":100,"cursor":cursor}),
                        remaining(),
                    )
                    .map_err(|_| refuse())?;
                if page["data"]
                    .as_array()
                    .ok_or_else(refuse)?
                    .iter()
                    .any(|row| row == id)
                {
                    break;
                }
                cursor = page["nextCursor"].clone();
                let next = cursor.as_str().ok_or_else(refuse)?;
                if !seen.insert(next.to_owned()) || seen.len() > 128 {
                    return Err(refuse());
                }
            }
            read = connection
                .request(
                    "thread/resume",
                    json!({"threadId":id,"excludeTurns":true,"modelProvider":provider}),
                    remaining(),
                )
                .map_err(|_| refuse())?;
            if read["thread"]["id"] != *id {
                return Err(refuse());
            }
        }
        let field = |key: &str| read.get(key).or_else(|| read["thread"].get(key));
        let tier = match field("serviceTier") {
            None => None,
            Some(v) if v.is_null() || v == "default" || v == "normal" => Some("normal".into()),
            Some(v) if v == "priority" || v == "fast" => Some("fast".into()),
            Some(_) => return Err(refuse()),
        };
        Ok(TurnSettings {
            model: field("model").and_then(Value::as_str).map(String::from),
            reasoning_effort: field("reasoningEffort")
                .and_then(Value::as_str)
                .map(String::from),
            service_tier: tier,
        })
    }

    pub fn update_defaults(
        &self,
        thread: &str,
        settings: &TurnSettings,
    ) -> Result<TurnSettings, Value> {
        self.update_defaults_with_gate(thread, settings, || Ok(()))
    }

    pub(crate) fn update_defaults_with_gate<G>(
        &self,
        thread: &str,
        settings: &TurnSettings,
        acquire_gate: impl FnOnce() -> Result<G, Value>,
    ) -> Result<TurnSettings, Value> {
        if settings == &TurnSettings::default() {
            return Err(refusal("settings_required"));
        }
        let deadline = Instant::now() + self.timeout;
        let remaining = || deadline.saturating_duration_since(Instant::now());
        let lock = || self.state.try_lock().map_err(|_| refusal("control_busy"));
        let read_thread = |connection: &mut CodexConnection| {
            let read = connection
                .request_until(
                    "thread/read",
                    json!({"threadId":thread,"includeTurns":false}),
                    deadline,
                )
                .map_err(|error| {
                    if matches!(
                        error,
                        RpcError::DeadlineBeforeSend | RpcError::Timeout { .. }
                    ) {
                        refusal("settings_update_deadline_elapsed")
                    } else {
                        refusal("thread_unavailable")
                    }
                })?;
            if read["thread"]["id"] != thread {
                return Err(refusal("thread_mismatch"));
            }
            Ok(read)
        };
        let read = read_thread(&mut lock()?.connection)?;
        let model = settings
            .model
            .as_deref()
            .or_else(|| read["thread"]["model"].as_str())
            .ok_or_else(|| refusal("current_model_unavailable"))?;
        let validate_options = |info: &Value| {
            if let Some(effort) = &settings.reasoning_effort {
                let allowed: Vec<_> = info["supportedReasoningEfforts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|row| row["reasoningEffort"].as_str())
                    .collect();
                if !allowed.contains(&effort.as_str()) {
                    return Err(
                        json!({"code":"unsupported_effort","model":model,"allowed":allowed,"effect":"none"}),
                    );
                }
            }
            match settings.service_tier.as_deref() {
                None => Ok(None),
                Some("normal") => Ok(Some("default")),
                Some("fast") if advertises_fast_tier(info) => Ok(Some("fast")),
                _ => Err(refusal("unsupported_service_tier")),
            }
        };
        let info = self
            .catalog
            .listed_model_matching(model, deadline, |info| validate_options(info).is_ok());
        if remaining().is_zero() {
            return Err(refusal("settings_update_deadline_elapsed"));
        }
        let info = info
            .map_err(|error| {
                refusal(match error.as_ref() {
                    CodexReadError::Rpc(RpcError::MalformedResponse { .. }) => {
                        "invalid_model_catalog"
                    }
                    _ => "model_catalog_unavailable",
                })
            })?
            .ok_or_else(|| refusal("unsupported_model"))?;
        let tier = validate_options(&info)?;
        let mut params = json!({"threadId":thread});
        if let Some(model) = &settings.model {
            params["model"] = json!(model);
        }
        if let Some(effort) = &settings.reasoning_effort {
            params["effort"] = json!(effort);
        }
        if let Some(tier) = tier {
            params["serviceTier"] = json!(tier);
        }
        let unknown = || json!({"code":"settings_update_unconfirmed","effect":"unknown"});
        let mut state = lock()?;
        let connection = &mut state.connection;
        // An implicit model can change while the control lock is released.
        if settings.model.is_none()
            && read_thread(connection)?["thread"]["model"].as_str() != Some(model)
        {
            return Err(refusal("current_model_changed"));
        }
        // Keep the control lock from revalidation through the update.
        let _gate = acquire_gate()?;
        connection.discard_thread_settings_notifications(thread);
        connection
            .request_until("thread/settings/update", params, deadline)
            .map_err(|error| {
                if matches!(error, RpcError::DeadlineBeforeSend) {
                    refusal("settings_update_deadline_elapsed")
                } else if definitely_not_sent(&error) {
                    refusal("settings_update_not_sent")
                } else {
                    unknown()
                }
            })?;
        let event = connection
            .wait_thread_settings(thread, remaining())
            .ok_or_else(unknown)?;
        let raw = &event["params"]["threadSettings"];
        let observed = TurnSettings {
            model: raw["model"].as_str().map(String::from),
            reasoning_effort: raw["effort"].as_str().map(String::from),
            service_tier: raw.get("serviceTier").and_then(|v| match v.as_str() {
                Some("default") | Some("normal") => Some("normal".into()),
                Some("fast" | "priority") => Some("fast".into()),
                None if v.is_null() => Some("normal".into()),
                _ => None,
            }),
        };
        if observed.overlay(settings) != observed {
            return Err(unknown());
        }
        Ok(observed)
    }
}
