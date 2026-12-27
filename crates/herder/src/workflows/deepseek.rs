mod progress;
mod session;
use super::*;
use crate::deepseek_workflow::{
    ExecutionStep, ModelEnvelope, MutationOutcome, ProtocolError, ToolCall, ToolLoop,
    ToolLoopLimits, ToolLoopState, ToolSpec,
};
use serde::Deserialize;
use tokio::task::JoinSet;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AskOptions {
    #[serde(default)]
    tools: Vec<ToolSpec>,
    #[serde(default)]
    instance: Option<String>,
    #[serde(default)]
    final_schema: Option<Value>,
    #[serde(default)]
    limits: Limits,
    #[serde(default = "default_timeout")]
    timeout_ms: u64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Limits {
    max_rounds: Option<u16>,
    max_tool_calls: Option<u16>,
    max_output_bytes: Option<usize>,
}

fn default_timeout() -> u64 {
    1_800_000
}

impl AskOptions {
    fn loop_(&self) -> Result<ToolLoop, String> {
        let defaults = ToolLoopLimits::default();
        ToolLoop::new(
            &self.tools,
            self.final_schema.as_ref(),
            ToolLoopLimits {
                max_rounds: self.limits.max_rounds.unwrap_or(defaults.max_rounds),
                max_tool_calls: self
                    .limits
                    .max_tool_calls
                    .unwrap_or(defaults.max_tool_calls),
                max_output_bytes: self
                    .limits
                    .max_output_bytes
                    .unwrap_or(defaults.max_output_bytes),
            },
        )
        .map_err(protocol_error)
    }
}

fn protocol_error(error: ProtocolError) -> String {
    format!("DeepSeek tool protocol: {error:?}")
}
fn turn_prompt(prompt: &str, round: u16) -> String {
    if let Ok(mut value) = serde_json::from_str::<Value>(prompt)
        && value["type"] == "tool_results"
        && let Some(object) = value.as_object_mut()
    {
        object.insert("round".into(), json!(round));
        return value.to_string();
    }
    format!("{prompt}\n\nHerder turn: {round}")
}
fn deepseek_remote_answer(
    messages: &Value,
    last_message_id: Option<&str>,
) -> Result<Option<WorkflowCompletion>, String> {
    use sha2::{Digest, Sha256};
    let Some(mut answer) = remote_answer(&json!({"status":"completed"}), messages, None, None)?
    else {
        return Ok(None);
    };
    let raw_id = &answer.message_id;
    let list = messages["page"]["messages"]
        .as_array()
        .or_else(|| messages["messages"].as_array());
    let prompt = list
        .and_then(|rows| rows.iter().rev().find(|row| row["role"] == "user"))
        .and_then(|row| row["text"].as_str())
        .unwrap_or_default();
    let mut hash = Sha256::new();
    hash.update((prompt.len() as u64).to_be_bytes());
    hash.update(prompt.as_bytes());
    hash.update(answer.text.as_bytes());
    let cursor = format!(
        "deepseek-v1:{}",
        hash.finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    if last_message_id == Some(cursor.as_str()) || last_message_id == Some(raw_id.as_str()) {
        return Ok(None);
    }
    answer.message_id = cursor;
    Ok(Some(answer))
}

impl WorkflowApplication {
    pub(super) fn drive_deepseek_once(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        pending: &[PendingCall],
        call: &PendingCall,
    ) {
        let inflight_key = format!("deepseek:{id}:{}", call.key);
        {
            let mut inflight = self
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned");
            if inflight.contains_key(&inflight_key) {
                return;
            }
            inflight.insert(inflight_key.clone(), id.to_owned());
        }
        let application = self.clone_for_task();
        let values = (
            id.to_owned(),
            source.to_owned(),
            journal.clone(),
            pending.to_vec(),
            call.clone(),
        );
        tokio::spawn(async move {
            application
                .drive_deepseek(values.0, values.1, values.2, values.3, values.4)
                .await;
            application.finish_host_operation(&inflight_key);
        });
    }

    async fn drive_deepseek(
        &self,
        id: String,
        source: String,
        journal: Journal,
        pending: Vec<PendingCall>,
        call: PendingCall,
    ) {
        let options: AskOptions = match serde_json::from_value(call.args["options"].clone()) {
            Ok(value) => value,
            Err(error) => {
                return self.fail_deepseek(
                    &id,
                    &source,
                    &journal,
                    &pending,
                    &call,
                    format!("invalid DeepSeek options: {error}"),
                );
            }
        };
        if let Some(tool) = options.tools.iter().find(|tool| {
            !matches!(
                tool.name.as_str(),
                "herder" | "git" | "mcp" | "deliver" | "callback"
            )
        }) {
            return self.fail_deepseek(
                &id,
                &source,
                &journal,
                &pending,
                &call,
                format!(
                    "DeepSeek tool '{}' is not available to workflows",
                    tool.name
                ),
            );
        }
        if let Some(tool) = options.tools.iter().find(|tool| {
            matches!(tool.name.as_str(), "herder" | "git")
                != (tool.effect == crate::deepseek_workflow::ToolEffect::Read)
        }) {
            return self.fail_deepseek(
                &id,
                &source,
                &journal,
                &pending,
                &call,
                format!(
                    "DeepSeek tool '{}' has an unsafe effect declaration",
                    tool.name
                ),
            );
        }
        let loop_ = match options.loop_() {
            Ok(value) => value,
            Err(error) => {
                return self.fail_deepseek(&id, &source, &journal, &pending, &call, error);
            }
        };
        let dispatch = self
            .jobs
            .get(&id)
            .ok()
            .flatten()
            .and_then(|job| job.result)
            .unwrap_or_else(|| json!({}));
        let saved = &dispatch["dispatch"][&call.key];
        let mut state: ToolLoopState =
            serde_json::from_value(saved["tool_loop_state"].clone()).unwrap_or_default();
        let session_ref = match saved["session_ref"].as_str() {
            Some(value) => value.to_owned(),
            None => match self.create_deepseek_session(&id, &call).await {
                Ok(value) => value,
                Err(error) => {
                    return self.fail_deepseek(&id, &source, &journal, &pending, &call, error);
                }
            },
        };
        let stage = saved["stage"].as_str().unwrap_or("ready");
        if stage == "reconcile" {
            return self.fail_deepseek(
                &id,
                &source,
                &journal,
                &pending,
                &call,
                "a DeepSeek mutation has UNKNOWN outcome and requires receipt reconciliation"
                    .into(),
            );
        }
        if stage == "executing" {
            let plan: Vec<ExecutionStep> = match serde_json::from_value(saved["plan"].clone()) {
                Ok(value) => value,
                Err(_) => {
                    return self.fail_deepseek(
                        &id,
                        &source,
                        &journal,
                        &pending,
                        &call,
                        "saved DeepSeek tool plan is invalid".into(),
                    );
                }
            };
            let results = match self
                .execute_deepseek_plan(&id, &call, &mut state, plan, true)
                .await
            {
                Ok(value) => value,
                Err(error) => {
                    return self.fail_deepseek(&id, &source, &journal, &pending, &call, error);
                }
            };
            let prompt = match tool_results_prompt(&results) {
                Ok(value) => value,
                Err(error) => {
                    return self.fail_deepseek(&id, &source, &journal, &pending, &call, error);
                }
            };
            self.persist_deepseek(
                &id,
                &call.key,
                &session_ref,
                &state,
                "ready",
                Some(&prompt),
                json!({"event":"tool_results","count":results.len()}),
            );
            return;
        }
        if stage == "ready" {
            let prompt = if state.rounds == 0 {
                loop_.protocol_prompt(
                    call.args["prompt"].as_str().unwrap_or_default(),
                    &options.tools,
                )
            } else {
                saved["next_prompt"].as_str().unwrap_or_default().to_owned()
            };
            if let Err(error) = self
                .send_deepseek(&id, &call, &session_ref, &prompt, state.rounds + 1)
                .await
            {
                return self.fail_deepseek(&id, &source, &journal, &pending, &call, error);
            }
            return;
        }
        let sent_at = saved["sent_at"].as_u64().unwrap_or(0);
        let last_message_id = saved["last_message_id"].as_str();
        let answer = match self
            .read_deepseek_answer(&session_ref, last_message_id)
            .await
        {
            Ok(Some(value)) => value,
            Ok(None) if unix_ms().saturating_sub(sent_at) <= options.timeout_ms => return,
            Ok(None) => {
                return self.fail_deepseek(
                    &id,
                    &source,
                    &journal,
                    &pending,
                    &call,
                    "DeepSeek answer timed out".into(),
                );
            }
            Err(error) => {
                return self.fail_deepseek(&id, &source, &journal, &pending, &call, error);
            }
        };
        let envelope = match loop_.accept(
            &mut state,
            &answer.text,
            &format!("workflow:{id}:{}", call.key),
        ) {
            Ok(value) => value,
            Err(
                error @ (ProtocolError::InvalidJson
                | ProtocolError::InvalidEnvelope
                | ProtocolError::InvalidFinal
                | ProtocolError::InvalidArguments(_)),
            ) => {
                let correction = format!(
                    "Your previous response was rejected: {error:?}. Reply again with exactly one valid JSON protocol object and no prose."
                );
                self.persist_deepseek_correction(
                    &id,
                    &call.key,
                    &session_ref,
                    &state,
                    &correction,
                    &answer.message_id,
                    json!({"event":"schema_correction","error":format!("{error:?}")}),
                );
                return;
            }
            Err(error) => {
                return self.fail_deepseek(
                    &id,
                    &source,
                    &journal,
                    &pending,
                    &call,
                    protocol_error(error),
                );
            }
        };
        match envelope {
            ModelEnvelope::Final { output } => {
                self.release_deepseek_slot(&id, &call.key);
                let mut completed = journal;
                stamp_journal(
                    &mut completed,
                    &call,
                    JournalValue::Ok {
                        ok: true,
                        value: output,
                        rev: 0,
                        issued_rev: 0,
                    },
                );
                self.spawn_advance(id, source, completed);
            }
            ModelEnvelope::ToolCalls { calls } => {
                let plan = loop_.plan(&mut state, calls, &format!("workflow:{id}:{}", call.key));
                if let Err(error) = self.persist_tool_plan(
                    &id,
                    &call.key,
                    &session_ref,
                    &state,
                    &plan,
                    &answer.message_id,
                ) {
                    return self.fail_deepseek(&id, &source, &journal, &pending, &call, error);
                }
                let results = match self
                    .execute_deepseek_plan(&id, &call, &mut state, plan, false)
                    .await
                {
                    Ok(value) => value,
                    Err(error) => {
                        return self.fail_deepseek(&id, &source, &journal, &pending, &call, error);
                    }
                };
                let prompt = match tool_results_prompt(&results) {
                    Ok(value) => value,
                    Err(error) => {
                        return self.fail_deepseek(&id, &source, &journal, &pending, &call, error);
                    }
                };
                self.persist_deepseek(
                    &id,
                    &call.key,
                    &session_ref,
                    &state,
                    "ready",
                    Some(&prompt),
                    json!({"event":"tool_results","count":results.len()}),
                );
            }
        }
    }


}

fn tool_result(call_id: String, result: Result<Value, String>) -> Value {
    match result {
        Ok(value) => json!({"id":call_id,"ok":true,"value":value}),
        Err(error) => json!({"id":call_id,"ok":false,"error":error}),
    }
}

fn tool_results_prompt(results: &[Value]) -> Result<String, String> {
    const LIMIT: usize = 15_950;
    let prompt = serde_json::to_string(&json!({"type":"tool_results","results":results}))
        .map_err(|error| error.to_string())?;
    if prompt.len() <= LIMIT {
        return Ok(prompt);
    }
    let compact_one = |result: &Value| -> Result<Value, String> {
        let source = result
            .get("error")
            .filter(|value| !value.is_null())
            .unwrap_or(&result["value"]);
        let original = serde_json::to_string(source).map_err(|error| error.to_string())?;
        let preview: String = original.chars().take(256).collect();
        let mut replacement = json!({
            "id":result["id"],"ok":result["ok"],
            "value":{"truncated":true,"preview":preview,"originalBytes":original.len()}
        });
        if result.get("error").is_some_and(|value| !value.is_null()) {
            replacement["error"] = replacement["value"].take();
        }
        Ok(replacement)
    };
    let mut compact = Vec::with_capacity(results.len());
    for result in results {
        let shortened = compact_one(result)?;
        compact.push(
            if serde_json::to_vec(result)
                .map_err(|error| error.to_string())?
                .len()
                <= serde_json::to_vec(&shortened)
                    .map_err(|error| error.to_string())?
                    .len()
            {
                result.clone()
            } else {
                shortened
            },
        );
    }
    for (index, result) in results.iter().enumerate() {
        let replacement = std::mem::replace(&mut compact[index], result.clone());
        if serde_json::to_vec(&json!({"type":"tool_results","results":compact}))
            .map_err(|error| error.to_string())?
            .len()
            > LIMIT
        {
            compact[index] = replacement;
        }
    }
    let prompt = serde_json::to_string(&json!({"type":"tool_results","results":compact}))
        .map_err(|error| error.to_string())?;
    (prompt.len() <= LIMIT)
        .then_some(prompt)
        .ok_or_else(|| "DeepSeek tool result metadata exceeds the browser message limit".into())
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod generation_tests;
