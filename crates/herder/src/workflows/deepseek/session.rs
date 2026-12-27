use super::*;

/// Pure: the name of the chat of one step. Generation 0 keeps the historical name.
fn session_name(id: &str, key: &str, generation: u64) -> String {
    let base = format!("wf_{id}_{}_deepseek", key.replace(':', "_"));
    if generation == 0 { base } else { format!("{base}_g{generation}") }
}

/// Pure: the delivery key of one round of a step. Generation 0 keeps the historical key.
fn request_key(id: &str, key: &str, round: u16, generation: u64) -> String {
    let base = format!("workflow:{id}:{key}:deepseek-round-{round}");
    if generation == 0 { base } else { format!("{base}:g{generation}") }
}

#[test]
fn a_rerun_is_named_after_its_generation_and_the_first_run_as_ever() {
    for (generation, name, key) in [
        (0, "wf_job_0_agent.ask_deepseek", "workflow:job:0:agent.ask:deepseek-round-2"),
        (1, "wf_job_0_agent.ask_deepseek_g1", "workflow:job:0:agent.ask:deepseek-round-2:g1"),
        (2, "wf_job_0_agent.ask_deepseek_g2", "workflow:job:0:agent.ask:deepseek-round-2:g2"),
    ] {
        assert_eq!(session_name("job", "0:agent.ask", generation), name);
        assert_eq!(request_key("job", "0:agent.ask", 2, generation), key);
    }
}

impl WorkflowApplication {
    /// Which rerun of the step this is. A rerun admitted before the names carried it has no `named_generations` and keeps
    /// the historical names: its chat may exist already.
    fn named_generation(&self, id: &str, key: &str) -> Result<u64, String> {
        let job = self.jobs.get(id).map_err(|error| error.to_string())?;
        Ok(job.and_then(|job| job.metadata).and_then(|metadata| metadata["named_generations"][key].as_u64()).unwrap_or(0))
    }

    pub(super) async fn create_deepseek_session(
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
                if !crate::adapters::profiles::tool_instance(&host.instance_ref) {
                    return Err("local workflow owner is not a confirmed DeepSeek instance".into());
                }
                (Arc::clone(&host.create), host.instance_ref.clone())
            };
        let generation = self.named_generation(id, &call.key)?;
        let result = port
            .call(
                &host.identity,
                catalog::Request::Create(catalog::Create::Named {
                    recover_only: false,
                    instance_ref,
                    name: session_name(id, &call.key, generation),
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

    pub(super) async fn send_deepseek(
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
        let request_key = request_key(id, &call.key, round, self.named_generation(id, &call.key)?);
        let result = port
            .call(
                &host.identity,
                catalog::Request::Deliver(catalog::Deliver::Session {
                    settings: None,
                    session_ref: session_ref.to_owned(),
                    message: prompt,
                    attachments: None,
                    mode: catalog::DeliveryMode::Start,
                    request_key: request_key.clone(),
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
        self.persist_deepseek(id, &call.key, session_ref, &state, "awaiting", None, json!({"event":"prompt_sent","round":round,"request_key":request_key,"sent_at":sent_at}));
        let _ = self.jobs.update(id, |job| {
            if let Some(result) = job.result.as_mut() {
                result["dispatch"][&call.key]["sent_at"] = json!(sent_at);
            }
        });
        Ok(())
    }

    pub(super) async fn read_deepseek_answer(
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
                        last: None,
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

    pub(super) async fn execute_deepseek_plan(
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
                        let run_id = id.to_owned();
                        set.spawn(async move {
                            let id = call.id.clone();
                            (id, app.execute_deepseek_tool(&run_id, &call, None).await)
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
                    let outcome = self.execute_deepseek_tool(id, &call, Some(&request_key)).await;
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

    pub(super) async fn execute_deepseek_tool(
        &self,
        run_id: &str,
        call: &ToolCall,
        request_key: Option<&str>,
    ) -> Result<Value, String> {
        if writes_as_read(&call.tool, &call.arguments) {
            return Err("herder goal_set is not available to DeepSeek; declare the mcp tool for it".into());
        }
        let mut args = call.arguments.clone();
        if let (Some(key), Some(object)) = (request_key, args.as_object_mut()) {
            object.entry("requestKey").or_insert_with(|| json!(key));
        }
        self.execute_immediate(run_id, &PendingCall {
            key: request_key.unwrap_or(&call.id).to_owned(),
            kind: call.tool.clone(),
            args,
            issued_rev: 0,
        })
        .await
    }

}

/// `herder` calls of DeepSeek run as reads: in parallel, without receipts and
/// again after a restart. Keep both coordination writes out of that path.
fn writes_as_read(name: &str, args: &Value) -> bool {
    name == "herder" && matches!(args["tool"].as_str(), Some("goal_set" | "mailbox_join" | "mailbox_post"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_write_of_herder_is_kept_out_of_reads() {
        for (name, tool, expected) in [
            ("herder", "goal_set", true),
            ("herder", "mailbox_post", true),
            ("herder", "mailbox_join", true),
            ("herder", "goal_list", false),
            ("mcp", "goal_set", false),
        ] {
            assert_eq!(writes_as_read(name, &json!({"tool": tool, "args": {}})), expected, "{name} {tool}");
        }
    }
}
