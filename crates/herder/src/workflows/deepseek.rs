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
            application
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned")
                .remove(&inflight_key);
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

    async fn create_deepseek_session(
        &self,
        id: &str,
        call: &PendingCall,
    ) -> Result<String, String> {
        let host = self.host.as_ref().ok_or("workflow host is unavailable")?;
        let (port, instance_ref): (Arc<dyn ApplicationPort>, String) =
            if let Some(fleet) = FLEET.get() {
                let instance = serde_json::from_value::<AskOptions>(call.args["options"].clone())
                    .ok()
                    .and_then(|options| options.instance)
                    .filter(|value| !value.is_empty())
                    .ok_or("DeepSeek instance is required in a multi-owner workflow")?;
                (Arc::clone(fleet), instance)
            } else {
                if !host.instance_ref.to_ascii_lowercase().contains("deepseek") {
                    return Err("local workflow owner is not a confirmed DeepSeek instance".into());
                }
                (Arc::clone(&host.create), host.instance_ref.clone())
            };
        let result = port
            .call(
                &host.identity,
                catalog::Request::Create(catalog::Create::Named {
                    recover_only: false,
                    instance_ref,
                    name: format!("wf_{}_{}_deepseek", id, call.key.replace(':', "_")),
                    title: Some(self.child_session_title(id, &call.key, &call.args)),
                    cwd: host.cwd.clone(),
                    model: None,
                    reasoning_effort: None,
                    service_tier: None,
                }),
            )
            .await
            .ok_or("DeepSeek session creation unavailable")?;
        if result.is_error == Some(true) {
            return Err(format!(
                "DeepSeek session creation failed: {:?}",
                result.structured_content
            ));
        }
        session_ref_from_create_content(&result.structured_content.unwrap_or(Value::Null))
            .map(|value| value.0)
            .ok_or("DeepSeek session creation returned no session_ref".into())
    }

    async fn send_deepseek(
        &self,
        id: &str,
        call: &PendingCall,
        session_ref: &str,
        prompt: &str,
        round: u16,
    ) -> Result<(), String> {
        let host = self.host.as_ref().ok_or("workflow host is unavailable")?;
        let prompt = turn_prompt(prompt, round);
        let port = FLEET
            .get()
            .cloned()
            .unwrap_or_else(|| Arc::clone(&host.deliver));
        let sent_at = unix_ms();
        let request_key = format!("workflow:{id}:{}:deepseek-round-{round}", call.key);
        let result = port
            .call(
                &host.identity,
                catalog::Request::Deliver(catalog::Deliver::Session {
                    settings: None,
                    session_ref: session_ref.to_owned(),
                    message: prompt,
                    attachments: None,
                    mode: catalog::DeliveryMode::Start,
                    request_key,
                    sender: None,
                    expected_turn: None,
                }),
            )
            .await
            .ok_or("DeepSeek delivery unavailable")?;
        if result.is_error == Some(true) && !delivery_may_have_landed(&result) {
            return Err(format!(
                "DeepSeek delivery failed: {:?}",
                result.structured_content
            ));
        }
        let state = self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .and_then(|job| job.result)
            .and_then(|result| {
                serde_json::from_value(result["dispatch"][&call.key]["tool_loop_state"].clone())
                    .ok()
            })
            .unwrap_or_default();
        self.persist_deepseek(id, &call.key, session_ref, &state, "awaiting", None, json!({"event":"prompt_sent","round":round,"request_key":format!("workflow:{id}:{}:deepseek-round-{round}", call.key),"sent_at":sent_at}));
        let _ = self.jobs.update(id, |job| {
            if let Some(result) = job.result.as_mut() {
                result["dispatch"][&call.key]["sent_at"] = json!(sent_at);
            }
        });
        Ok(())
    }

    async fn read_deepseek_answer(
        &self,
        session_ref: &str,
        last_message_id: Option<&str>,
    ) -> Result<Option<WorkflowCompletion>, String> {
        let host = self.host.as_ref().ok_or("workflow host is unavailable")?;
        if let Some(fleet) = FLEET.get() {
            let response = fleet
                .call(
                    &host.identity,
                    catalog::Request::Session(catalog::Session::Messages {
                        session_ref: session_ref.to_owned(),
                        cursor: None,
                    }),
                )
                .await
                .ok_or("DeepSeek message read unavailable")?;
            if response.is_error == Some(true) {
                return Err(format!(
                    "DeepSeek message read failed: {:?}",
                    response.structured_content
                ));
            }
            deepseek_remote_answer(
                &response.structured_content.unwrap_or(Value::Null),
                last_message_id,
            )
        } else {
            host.reader.completion(session_ref, last_message_id)
        }
    }

    async fn execute_deepseek_plan(
        &self,
        id: &str,
        parent: &PendingCall,
        state: &mut ToolLoopState,
        plan: Vec<ExecutionStep>,
        resume: bool,
    ) -> Result<Vec<Value>, String> {
        let mut results: Vec<Value> = self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .and_then(|job| job.result)
            .and_then(|result| {
                result["dispatch"][&parent.key]["tool_results"]
                    .as_array()
                    .cloned()
            })
            .unwrap_or_default();
        for step in plan {
            match step {
                ExecutionStep::ReadBatch { calls } => {
                    let mut set = JoinSet::new();
                    for call in calls
                        .into_iter()
                        .filter(|call| !results.iter().any(|result| result["id"] == call.id))
                    {
                        let app = self.clone_for_task();
                        set.spawn(async move {
                            let id = call.id.clone();
                            (id, app.execute_deepseek_tool(&call, None).await)
                        });
                    }
                    while let Some(joined) = set.join_next().await {
                        let (call_id, result) = joined.map_err(|error| error.to_string())?;
                        results.push(tool_result(call_id, result));
                    }
                    self.persist_tool_results(id, &parent.key, state, &results);
                }
                ExecutionStep::Mutation { call, request_key } => {
                    if results.iter().any(|result| result["id"] == call.id) {
                        continue;
                    }
                    if resume
                        && state.mutations.get(&request_key).is_some_and(|outcome| {
                            matches!(
                                outcome,
                                MutationOutcome::Started
                                    | MutationOutcome::Unknown
                                    | MutationOutcome::Accepted
                            )
                        })
                    {
                        return Err(format!(
                            "DeepSeek mutation {request_key} requires receipt reconciliation; automatic replay refused"
                        ));
                    }
                    self.ensure_deepseek_active(id, &parent.key)?;
                    state
                        .mutations
                        .insert(request_key.clone(), MutationOutcome::Started);
                    self.persist_tool_results_checked(id, &parent.key, state, &results)?;
                    self.ensure_deepseek_active(id, &parent.key)?;
                    let outcome = self.execute_deepseek_tool(&call, Some(&request_key)).await;
                    let mutation = match &outcome {
                        Ok(value)
                            if value["effect"] == "unknown"
                                || !value["_herder_delivery_task"].is_null() =>
                        {
                            MutationOutcome::Unknown
                        }
                        Ok(_) => MutationOutcome::Accepted,
                        Err(_) => MutationOutcome::Unknown,
                    };
                    state
                        .mutations
                        .insert(request_key.clone(), mutation.clone());
                    let session_ref = self
                        .jobs
                        .get(id)
                        .ok()
                        .flatten()
                        .and_then(|job| job.result)
                        .and_then(|r| {
                            r["dispatch"][&parent.key]["session_ref"]
                                .as_str()
                                .map(str::to_owned)
                        })
                        .unwrap_or_default();
                    results.push(tool_result(call.id, outcome));
                    self.persist_tool_progress(
                        id,
                        &parent.key,
                        &session_ref,
                        state,
                        &results,
                        if mutation == MutationOutcome::Unknown {
                            "reconcile"
                        } else {
                            "executing"
                        },
                        json!({"event":"mutation","request_key":request_key,"outcome":mutation}),
                    )?;
                    if mutation == MutationOutcome::Unknown {
                        return Err(
                            "DeepSeek mutation outcome is UNKNOWN; automatic replay refused".into(),
                        );
                    }
                }
            }
        }
        Ok(results)
    }

    async fn execute_deepseek_tool(
        &self,
        call: &ToolCall,
        request_key: Option<&str>,
    ) -> Result<Value, String> {
        let mut args = call.arguments.clone();
        if let (Some(key), Some(object)) = (request_key, args.as_object_mut()) {
            object.entry("requestKey").or_insert_with(|| json!(key));
        }
        self.execute_immediate(&PendingCall {
            key: request_key.unwrap_or(&call.id).to_owned(),
            kind: call.tool.clone(),
            args,
            issued_rev: 0,
        })
        .await
    }

    fn persist_deepseek(
        &self,
        id: &str,
        key: &str,
        session_ref: &str,
        state: &ToolLoopState,
        stage: &str,
        next_prompt: Option<&str>,
        audit: Value,
    ) {
        let _ = self.jobs.update(id, |job| {
            let mut result = job.result.clone().unwrap_or_else(|| json!({}));
            let slot = &mut result["dispatch"][key];
            slot["session_ref"] = json!(session_ref);
            slot["tool_loop_state"] = json!(state);
            slot["stage"] = json!(stage);
            if let Some(prompt) = next_prompt {
                slot["next_prompt"] = json!(prompt);
            }
            if !slot["audit"].is_array() {
                slot["audit"] = json!([]);
            }
            slot["audit"].as_array_mut().expect("array").push(audit);
            result["source"] = job
                .metadata
                .as_ref()
                .and_then(|m| m["source"].as_str())
                .map_or(Value::Null, |s| json!(s));
            job.result = Some(result);
            if job.state != JobState::Cancelling {
                job.state = JobState::Waiting;
            }
            job.status_message = Some(format!("DeepSeek tool loop: {stage}"));
        });
    }

    fn persist_tool_results(&self, id: &str, key: &str, state: &ToolLoopState, results: &[Value]) {
        let _ = self.jobs.update(id, |job| {
            if let Some(result) = job.result.as_mut() {
                result["dispatch"][key]["tool_loop_state"] = json!(state);
                result["dispatch"][key]["tool_results"] = json!(results);
            }
        });
    }

    fn persist_deepseek_correction(
        &self,
        id: &str,
        key: &str,
        session_ref: &str,
        state: &ToolLoopState,
        correction: &str,
        message_id: &str,
        audit: Value,
    ) {
        let _ = self.jobs.update(id, |job| {
            let mut result = job.result.clone().unwrap_or_else(|| json!({}));
            let slot = &mut result["dispatch"][key];
            slot["session_ref"] = json!(session_ref);
            slot["tool_loop_state"] = json!(state);
            slot["stage"] = json!("ready");
            slot["next_prompt"] = json!(correction);
            slot["last_message_id"] = json!(message_id);
            if !slot["audit"].is_array() {
                slot["audit"] = json!([]);
            }
            slot["audit"].as_array_mut().expect("array").push(audit);
            job.result = Some(result);
            if job.state != JobState::Cancelling {
                job.state = JobState::Waiting;
            }
        });
    }

    fn persist_tool_results_checked(
        &self,
        id: &str,
        key: &str,
        state: &ToolLoopState,
        results: &[Value],
    ) -> Result<(), String> {
        let saved = self
            .jobs
            .update(id, |job| {
                if job.state == JobState::Cancelling {
                    return;
                }
                if let Some(result) = job.result.as_mut() {
                    result["dispatch"][key]["tool_loop_state"] = json!(state);
                    result["dispatch"][key]["tool_results"] = json!(results);
                }
            })
            .map_err(|error| error.to_string())?
            .ok_or("DeepSeek workflow job disappeared")?;
        let saved_state: ToolLoopState = serde_json::from_value(
            saved.result.unwrap_or_default()["dispatch"][key]["tool_loop_state"].clone(),
        )
        .map_err(|_| "DeepSeek mutation intent was not persisted")?;
        (saved_state == *state)
            .then_some(())
            .ok_or_else(|| "DeepSeek workflow was cancelled before mutation dispatch".into())
    }

    fn persist_tool_plan(
        &self,
        id: &str,
        key: &str,
        session_ref: &str,
        state: &ToolLoopState,
        plan: &[ExecutionStep],
        message_id: &str,
    ) -> Result<(), String> {
        let saved = self
            .jobs
            .update(id, |job| {
                if job.state == JobState::Cancelling {
                    return;
                }
                if let Some(result) = job.result.as_mut() {
                    let slot = &mut result["dispatch"][key];
                    slot["session_ref"] = json!(session_ref);
                    slot["tool_loop_state"] = json!(state);
                    slot["stage"] = json!("executing");
                    slot["plan"] = json!(plan);
                    slot["tool_results"] = json!([]);
                    slot["last_message_id"] = json!(message_id);
                    if !slot["audit"].is_array() {
                        slot["audit"] = json!([]);
                    }
                    slot["audit"]
                        .as_array_mut()
                        .expect("array")
                        .push(json!({"event":"tool_plan"}));
                }
            })
            .map_err(|error| error.to_string())?
            .ok_or("DeepSeek workflow job disappeared")?;
        let slot = &saved.result.unwrap_or_default()["dispatch"][key];
        (slot["stage"] == "executing"
            && slot["plan"] == json!(plan)
            && slot["tool_loop_state"] == json!(state))
        .then_some(())
        .ok_or_else(|| "DeepSeek tool plan was not durably persisted".into())
    }

    fn ensure_deepseek_active(&self, id: &str, key: &str) -> Result<(), String> {
        let job = self
            .jobs
            .get(id)
            .map_err(|error| error.to_string())?
            .ok_or("DeepSeek workflow job disappeared")?;
        if matches!(job.state, JobState::Cancelling | JobState::Cancelled) {
            return Err("DeepSeek workflow was cancelled before tool dispatch".into());
        }
        job.result
            .as_ref()
            .and_then(|result| result["dispatch"][key]["stage"].as_str())
            .filter(|stage| *stage == "executing")
            .map(|_| ())
            .ok_or_else(|| "DeepSeek tool call is no longer active".into())
    }

    fn release_deepseek_slot(&self, id: &str, key: &str) {
        let _ = self.jobs.update(id, |job| {
            if let Some(result) = job.result.as_mut() {
                result["dispatch"][key]["slot"] = Value::Null;
            }
        });
    }

    fn persist_tool_progress(
        &self,
        id: &str,
        key: &str,
        session_ref: &str,
        state: &ToolLoopState,
        results: &[Value],
        stage: &str,
        audit: Value,
    ) -> Result<(), String> {
        let saved = self
            .jobs
            .update(id, |job| {
                if let Some(result) = job.result.as_mut() {
                    let slot = &mut result["dispatch"][key];
                    slot["session_ref"] = json!(session_ref);
                    slot["tool_loop_state"] = json!(state);
                    slot["tool_results"] = json!(results);
                    slot["stage"] = json!(stage);
                    if !slot["audit"].is_array() {
                        slot["audit"] = json!([]);
                    }
                    slot["audit"].as_array_mut().expect("array").push(audit);
                    if job.state != JobState::Cancelling {
                        job.state = JobState::Waiting;
                    }
                }
            })
            .map_err(|error| error.to_string())?
            .ok_or("DeepSeek workflow job disappeared")?;
        (saved.result.unwrap_or_default()["dispatch"][key]["tool_loop_state"] == json!(state))
            .then_some(())
            .ok_or_else(|| "DeepSeek mutation receipt was not durably persisted".into())
    }

    fn fail_deepseek(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        pending: &[PendingCall],
        call: &PendingCall,
        error: String,
    ) {
        self.release_deepseek_slot(id, &call.key);
        let mut failed = journal.clone();
        stamp_journal(
            &mut failed,
            call,
            JournalValue::Err {
                ok: false,
                error: error.clone(),
                rev: 0,
                issued_rev: 0,
            },
        );
        self.spawn_advance(id.to_owned(), source.to_owned(), failed);
        eprintln!("[workflow {id} {}] {error}", call.key);
        let _ = pending;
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
mod tests {
    use super::*;
    #[test]
    fn identical_turns_do_not_hide_a_new_answer_or_reconsume_the_old_one() {
        let results = r#"{"type":"tool_results","results":[]}"#;
        let first_prompt = turn_prompt(results, 2);
        let second_prompt = turn_prompt(results, 3);
        assert_ne!(first_prompt, second_prompt);
        let before = json!({"page":{"messages":[{"role":"user","text":first_prompt},{"role":"assistant","id":"assistant-4","text":"same answer"}]}});
        let old = deepseek_remote_answer(&before, None).unwrap().unwrap();
        assert!(
            deepseek_remote_answer(&before, Some(&old.message_id))
                .unwrap()
                .is_none()
        );
        let after = json!({"page":{"messages":[{"role":"user","text":second_prompt},{"role":"assistant","id":"assistant-4","text":"same answer"}]}});
        let new = deepseek_remote_answer(&after, Some(&old.message_id))
            .unwrap()
            .unwrap();
        assert!(
            deepseek_remote_answer(&after, Some(&new.message_id))
                .unwrap()
                .is_none()
        );
        assert!(serde_json::from_str::<Value>(&second_prompt).is_ok());
    }
    #[test]
    fn later_deepseek_answer_survives_reused_dom_position() {
        let before = json!({"page":{"messages":[{"role":"user","text":"read"},{"role":"assistant","id":"assistant-4","text":"first answer"}]}});
        let after = json!({"page":{"messages":[{"role":"user","text":"tool results"},{"role":"assistant","id":"assistant-4","text":"later answer"}]}});
        let first = deepseek_remote_answer(&before, None).unwrap().unwrap();
        assert!(
            deepseek_remote_answer(&before, Some(&first.message_id))
                .unwrap()
                .is_none()
        );
        let awaiting = json!({"page":{"messages":[{"role":"user","text":"read"},{"role":"assistant","id":"assistant-4","text":"first answer"},{"role":"user","text":"tool results"}]}});
        assert!(
            deepseek_remote_answer(&awaiting, Some(&first.message_id))
                .unwrap()
                .is_none()
        );
        let later = deepseek_remote_answer(&after, Some(&first.message_id))
            .unwrap()
            .unwrap();
        assert_eq!(later.text, "later answer");
        assert!(
            deepseek_remote_answer(&after, Some(&later.message_id))
                .unwrap()
                .is_none()
        );
    }
    use crate::auth::identity::{PrincipalId, VerifiedPrincipal};
    use crate::mcp::catalog::Request;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeBrowser {
        sends: Arc<AtomicUsize>,
        sessions: Arc<Mutex<Vec<String>>>,
        prompts: Arc<Mutex<Vec<String>>>,
    }

    impl ApplicationPort for FakeBrowser {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                match request {
                    Request::Create(_) => Some(CallToolResult::structured(
                        json!({"session_ref":"deepseek:test","address":{"native_session_id":"deepseek-native"}}),
                    )),
                    Request::Deliver(catalog::Deliver::Session {
                        session_ref,
                        message,
                        ..
                    }) => {
                        self.sessions.lock().unwrap().push(session_ref);
                        self.prompts.lock().unwrap().push(message);
                        self.sends.fetch_add(1, Ordering::SeqCst);
                        Some(CallToolResult::structured(json!({"outcome":"confirmed"})))
                    }
                    _ => None,
                }
            })
        }
    }

    struct FakeAnswers {
        sends: Arc<AtomicUsize>,
        path: String,
    }
    impl WorkflowCompletionReader for FakeAnswers {
        fn completion(
            &self,
            _: &str,
            last_message_id: Option<&str>,
        ) -> Result<Option<WorkflowCompletion>, String> {
            let (message_id, text) = match self.sends.load(Ordering::SeqCst) {
                1 => ("one", json!({"type":"tool_calls","calls":[
                    {"id":"a","tool":"git","arguments":{"op":"branches","path":self.path}},
                    {"id":"b","tool":"git","arguments":{"op":"branches","path":self.path}},
                    {"id":"c","tool":"callback","arguments":{"sessionId":"safe","text":"one effect"}}
                ]}).to_string()),
                n if n >= 2 => ("two", r#"{"type":"final","output":{"done":true}}"#.into()),
                _ => return Ok(None),
            };
            Ok(
                (last_message_id != Some(message_id)).then(|| WorkflowCompletion {
                    message_id: message_id.into(),
                    text,
                }),
            )
        }
    }

    struct FakeCallback(Arc<AtomicUsize>);
    impl WorkflowCallback for FakeCallback {
        fn send(&self, _: &str, _: &str, _: &str) -> Result<Value, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"delivered":true}))
        }
    }

    fn identity() -> ConnectionIdentity {
        ConnectionIdentity::new(
            Caller::Principal(VerifiedPrincipal {
                id: PrincipalId("owner".into()),
            }),
            None,
        )
    }

    #[tokio::test]
    async fn fake_browser_resumes_one_chat_batches_reads_and_runs_one_mutation() {
        let directory = tempfile::tempdir().unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-b", "main"])
                .current_dir(directory.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        std::fs::write(directory.path().join("README"), "test").unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["add", "."])
                .current_dir(directory.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(
            std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@example.invalid",
                    "commit",
                    "-m",
                    "test",
                ])
                .current_dir(directory.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        let sends = Arc::new(AtomicUsize::new(0));
        let callbacks = Arc::new(AtomicUsize::new(0));
        let sessions = Arc::new(Mutex::new(Vec::new()));
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let browser: Arc<dyn ApplicationPort> = Arc::new(FakeBrowser {
            sends: Arc::clone(&sends),
            sessions: Arc::clone(&sessions),
            prompts: Arc::clone(&prompts),
        });
        let database = directory.path().join("owner.db");
        let make = || {
            Arc::new(
                WorkflowApplication::open(&database)
                    .unwrap()
                    .with_host(WorkflowHost {
                        identity: identity(),
                        create: Arc::clone(&browser),
                        create_resolver: None,
                        deliver: Arc::clone(&browser),
                        mcp: None,
                        callback: Some(Arc::new(FakeCallback(Arc::clone(&callbacks)))),
                        reader: Arc::new(FakeAnswers {
                            sends: Arc::clone(&sends),
                            path: directory.path().to_string_lossy().into_owned(),
                        }),
                        instance_ref: "deepseek-test".into(),
                        cwd: directory.path().to_string_lossy().into_owned(),
                        reads: OnceLock::new(),
                    }),
            )
        };
        let options = json!({
            "tools": [
                {"name":"git","effect":"read","inputSchema":{"type":"object","required":["op","path"],"properties":{"op":{"const":"branches"},"path":{"const":directory.path().to_string_lossy()}},"additionalProperties":false}},
                {"name":"callback","effect":"write","inputSchema":{"type":"object","required":["sessionId","text"],"properties":{"sessionId":{"type":"string"},"text":{"type":"string"}},"additionalProperties":false}}
            ],
            "finalSchema":{"type":"object","required":["done"],"properties":{"done":{"const":true}},"additionalProperties":false}
        });
        let source = format!(
            "export default async function main() {{ return await agent(\"deepseek\").ask(\"prove tools\", JSON.parse({:?})); }}",
            options.to_string()
        );
        let first = make();
        let job = first
            .start_run("deepseek-ci".into(), source, Value::Null)
            .unwrap();
        for _ in 0..400 {
            first.tick();
            if callbacks.load(Ordering::SeqCst) >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(sends.load(Ordering::SeqCst), 1);
        assert_eq!(callbacks.load(Ordering::SeqCst), 1);
        for _ in 0..200 {
            if first.inflight.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(first.inflight.lock().unwrap().is_empty());
        drop(first); // restart after the accepted mutation, before tool results are delivered
        let resumed = make();
        for _ in 0..400 {
            resumed.tick();
            if resumed
                .jobs
                .get(&job.id)
                .unwrap()
                .is_some_and(|job| job.state.terminal())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let done = resumed.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(done.state, JobState::Completed, "{done:?}");
        assert_eq!(done.result, Some(json!({"done":true})));
        assert_eq!(callbacks.load(Ordering::SeqCst), 1);
        assert_eq!(sends.load(Ordering::SeqCst), 2);
        let tool_results: Value = serde_json::from_str(&prompts.lock().unwrap()[1]).unwrap();
        for id in ["a", "b"] {
            assert!(
                tool_results["results"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|result| { result["id"] == id && result["ok"] == true })
            );
        }
        assert_eq!(
            sessions.lock().unwrap().as_slice(),
            ["deepseek:test", "deepseek:test"]
        );
    }

    #[test]
    fn oversized_tool_results_are_explicitly_compacted_below_browser_limit() {
        let prompt = tool_results_prompt(&[
            json!({"id":"small","ok":false,"error":"keep this error"}),
            json!({"id":"large","ok":true,"value":format!("prefix:{}", "x".repeat(20_000))}),
        ])
        .unwrap();
        assert!(prompt.len() < 16_000);
        assert!(prompt.contains("\"truncated\":true"));
        assert!(prompt.contains("keep this error"));
        assert!(prompt.contains("prefix:"));

        let two_large = tool_results_prompt(&[
            json!({"id":"first","ok":true,"value":"a".repeat(15_700)}),
            json!({"id":"second","ok":true,"value":"b".repeat(20_000)}),
        ])
        .unwrap();
        assert!(two_large.len() < 16_000);
        assert_eq!(two_large.matches("\"truncated\":true").count(), 2);

        let mut mixed: Vec<_> = (0..24)
            .map(|index| json!({"id":format!("e{index}"),"ok":false,"error":format!("short-{index}-{}", "p".repeat(300))}))
            .collect();
        mixed.push(json!({"id":"huge","ok":true,"value":"z".repeat(20_000)}));
        let mixed = tool_results_prompt(&mixed).unwrap();
        assert!(mixed.len() < 16_000);
        assert!(mixed.contains("short-0-"));
        assert!(mixed.contains("\"truncated\":true"));
    }
}
