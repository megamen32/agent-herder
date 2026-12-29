use super::*;

impl WorkflowApplication {
    /// Deliver an answer into the child session that asked and re-arm its
    /// poll, so the next terminal turn resolves the ask.
    pub(super) async fn deliver_answer(
        &self,
        id: &str,
        call: &PendingCall,
        dispatch: &Value,
        question: &Value,
        source: &str,
        text: &str,
        host: &Arc<WorkflowHost>,
    ) -> bool {
        if question["form"].is_object() {
            return self.answer_form(id, call, dispatch, question, source, text, host).await;
        }
        let Some(session_ref) = dispatch["session_ref"].as_str() else {
            return false;
        };
        let question_id = question["id"].as_str().unwrap_or_default();
        let request_key = format!("wf-answer:{}:{}:{question_id}", id, call.key);
        let request = catalog::Request::Deliver(catalog::Deliver::Session {
            settings: None,
            session_ref: session_ref.to_owned(),
            message: child_answer_message(source, text),
            attachments: None,
            mode: catalog::DeliveryMode::Start,
            request_key: request_key.clone(),
            sender: None,
            expected_turn: None,
        });
        let port = if dispatch["remote"] == true {
            FLEET.get()
        } else {
            Some(&host.deliver)
        };
        let Some(port) = port else {
            return false;
        };
        let Some(receipt) = port.call(&host.identity, request).await else {
            return false;
        };
        if receipt.is_error == Some(true) && !delivery_may_have_landed(&receipt) {
            return false;
        }
        let _ = self.jobs.update(id, |job| {
            if !questions::current(job, &call.key, dispatch) {
                return;
            }
            let metadata = job.metadata.get_or_insert_with(|| json!({}));
            if metadata["leader"]["inflight"]["id"] == question["id"]
                && let Some(leader) = metadata["leader"].as_object_mut() {
                leader.remove("inflight");
            }
            if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                let dispatch = &mut result["dispatch"][&call.key];
                dispatch["question"] = Value::Null;
                dispatch["turn_id"] = json!(native_delivery_id(&receipt));
                dispatch["terminal_turn"] = json!(false);
                dispatch["awaiting_receipt"] = json!(delivery_requires_receipt(&receipt));
                dispatch["delivery_key"] = json!(request_key);
                dispatch["last_message_id"] = question["message_id"].clone();
                dispatch["last_activity_at"] = json!(unix_ms());
                dispatch["idle_probe"] = Value::Null;
                dispatch["idle_delivery_key"] = Value::Null;
            }
        });
        true
    }

    /// `workflow answer {run_id, question_id, text}`: the human resolves a
    /// question parked for them.
    pub(super) async fn answer_question(
        &self,
        run_id: &str,
        question_id: &str,
        text: &str,
    ) -> Result<JobRecord, &'static str> {
        let job = self
            .jobs
            .get(run_id)
            .map_err(|_| "workflow_store_unavailable")?
            .ok_or("workflow_run_not_found")?;
        let result = job.result.as_ref().ok_or("workflow_question_not_found")?;
        let host = self.host.as_ref().ok_or("workflow_host_unavailable")?;
        let entry = result["dispatch"]
            .as_object()
            .and_then(|dispatch| {
                dispatch.iter().find(|(_, dispatch)| {
                    dispatch["question"]["id"] == json!(question_id)
                        && dispatch["question"]["state"] == json!("human")
                })
            })
            .map(|(key, dispatch)| (key.clone(), dispatch.clone()))
            .ok_or("workflow_question_not_found")?;
        if job.state != JobState::Waiting {
            return Err("workflow_question_not_found");
        }
        let call = result["pending"]
            .as_array()
            .and_then(|pending| {
                pending
                    .iter()
                    .find(|call| call["key"] == json!(entry.0))
                    .and_then(|call| serde_json::from_value::<PendingCall>(call.clone()).ok())
            })
            .ok_or("workflow_question_not_found")?;
        if !self
            .deliver_answer(
                run_id,
                &call,
                &entry.1,
                &entry.1["question"],
                "the human",
                text,
                host,
            )
            .await
        {
            return Err("workflow_answer_delivery_failed");
        }
        crate::mcp::catalog_watch::question_changed();
        self.push_event(
            run_id,
            json!({"kind": "answer", "value": {"id": question_id, "source": "human"}}),
        );
        // The leader that escalated learns the human's decision as context.
        if entry.1["question"]["escalation"].is_string()
            && let Some(session_ref) = self
                .jobs
                .get(run_id)
                .ok()
                .flatten()
                .and_then(|job| job.metadata)
                .map(|metadata| metadata["leader"]["session_ref"].clone())
            && let Some(session_ref) = session_ref.as_str()
        {
            let request = catalog::Request::Deliver(catalog::Deliver::Session {
                settings: None,
                session_ref: session_ref.to_owned(),
                message: format!(
                    "The question you escalated ({}) was answered by the human: {text}",
                    entry.1["question"]["text"].as_str().unwrap_or_default()
                ),
                attachments: None,
                mode: catalog::DeliveryMode::Start,
                request_key: format!("wf-escalation:{run_id}:{question_id}"),
                sender: None,
                expected_turn: None,
            });
            let _ = host.deliver.call(&host.identity, request).await;
        }
        self.jobs
            .get(run_id)
            .map_err(|_| "workflow_store_unavailable")?
            .ok_or("workflow_run_not_found")
    }

    /// One message to the run's callback parent about a question waiting for
    /// the human; recorded, never retried.
    pub(super) fn notify_human(&self, id: &str) {
        crate::mcp::catalog_watch::question_changed();
        let Some(host) = self.host.as_ref() else {
            return;
        };
        let Some(callback) = host.callback.as_ref() else {
            return;
        };
        let job = self.jobs.get(id).ok().flatten();
        let Some(owner) = job.as_ref().and_then(|job| job.owner_session_id.clone()) else {
            return;
        };
        let question = job
            .as_ref()
            .and_then(|job| job.result.as_ref())
            .and_then(|result| result["dispatch"].as_object())
            .and_then(|dispatch| {
                dispatch
                    .values()
                    .find(|dispatch| dispatch["question"]["state"] == json!("human"))
                    .map(|dispatch| dispatch["question"].clone())
            })
            .filter(|question| question["notified"] != true);
        let Some(question) = question else {
            return;
        };
        let message = format!(
            "Workflow run {id} is waiting for the human: {}. Answer with workflow answer {{run_id: \"{id}\", question_id: \"{}\", text: \"...\"}}.",
            question["text"].as_str().unwrap_or_default(),
            question["id"].as_str().unwrap_or_default()
        );
        if callback
            .send(&owner, &message, question["id"].as_str().unwrap_or(id))
            .is_ok()
        {
            let _ = self.jobs.update(id, |job| {
                if let Some(result) = job.result.as_mut().filter(|result| result.is_object())
                    && let Some(dispatch) = result["dispatch"].as_object_mut()
                {
                    for dispatch in dispatch.values_mut() {
                        if dispatch["question"]["state"] == json!("human") {
                            dispatch["question"]["notified"] = json!(true);
                        }
                    }
                }
            });
        }
    }

    pub(super) fn push_event(&self, id: &str, event: Value) {
        let _ = self.jobs.update(id, |job| {
            let metadata = job.metadata.get_or_insert_with(|| json!({}));
            if !metadata["events"].is_array() {
                metadata["events"] = json!([]);
            }
            metadata["events"]
                .as_array_mut()
                .expect("events is an array")
                .push(event);
        });
    }
}
