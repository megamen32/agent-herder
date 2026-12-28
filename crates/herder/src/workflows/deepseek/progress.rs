use super::*;

impl WorkflowApplication {
    pub(super) fn persist_deepseek(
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

    pub(super) fn persist_tool_results(&self, id: &str, key: &str, state: &ToolLoopState, results: &[Value]) {
        let _ = self.jobs.update(id, |job| {
            if let Some(result) = job.result.as_mut() {
                result["dispatch"][key]["tool_loop_state"] = json!(state);
                result["dispatch"][key]["tool_results"] = json!(results);
            }
        });
    }

    pub(super) fn persist_deepseek_correction(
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

    pub(super) fn persist_tool_results_checked(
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

    pub(super) fn persist_tool_plan(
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

    pub(super) fn ensure_deepseek_active(&self, id: &str, key: &str) -> Result<(), String> {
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

    pub(super) fn release_deepseek_slot(&self, id: &str, key: &str) {
        let _ = self.jobs.update(id, |job| {
            if let Some(result) = job.result.as_mut() {
                result["dispatch"][key]["slot"] = Value::Null;
            }
        });
    }

    pub(super) fn persist_tool_progress(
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

    pub(super) fn fail_deepseek(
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
        crate::application::log_queue::line(format!("[workflow {id} {}] {error}", call.key));
        let _ = pending;
    }
}
