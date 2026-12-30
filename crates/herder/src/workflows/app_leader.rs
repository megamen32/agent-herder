use super::*;

impl WorkflowApplication {
    /// Deliver one child question to the run's leader session, creating it on
    /// the first question of a `{prompt}` leader.
    pub(super) fn route_leader_question(&self, id: &str, call: &PendingCall, dispatch: &Value) {
        let Some(host) = self.host.clone() else {
            return;
        };
        let key = format!("leaderq:{id}:{}", call.key);
        if !self.claim_ask_task(&key, id) {
            return;
        }
        let application = self.clone_for_task();
        let (id, call, dispatch) = (id.to_owned(), call.clone(), dispatch.clone());
        tokio::spawn(async move {
            let mut routed = false;
            let mut config = Value::Null;
            let mut question = Value::Null;
            let mut step = Value::Null;
            let saved = application.jobs.update(&id, |job| {
                if !questions::current(job, &call.key, &dispatch) {
                    return;
                }
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                let mut leader = metadata["leader"].take();
                // The inflight claim was taken by drive_question; keep it and
                // route exactly one leader turn.
                if leader["inflight"]["key"] != json!(call.key) || leader["creating"] == true {
                    metadata["leader"] = leader;
                    return;
                }
                question = job
                    .result
                    .as_ref()
                    .map(|result| result["dispatch"][&call.key]["question"].clone())
                    .unwrap_or(Value::Null);
                // The call key is the step path, e.g. step:review#2@<hash>/0:agent.ask.
                step = json!(call.key);
                if let Some(name) = metadata["workflow_name"].as_str() {
                    let name = name.to_owned();
                    step = json!(format!("{name}:{}", call.key));
                }
                if !question.is_object() {
                    metadata["leader"] = leader;
                    return;
                }
                leader["creating"] = json!(true);
                config = leader.clone();
                metadata["leader"] = leader;
                routed = true;
            });
            if saved.is_err() || !routed {
                application
                    .inflight
                    .lock()
                    .expect("workflow dispatch state is not poisoned")
                    .remove(&key);
                return;
            };
            // Resolve or create the leader session.
            let session = if let Some(session_ref) = config["session_ref"].as_str() {
                Some((
                    session_ref.to_owned(),
                    config["native_session_id"].as_str().map(str::to_owned),
                ))
            } else {
                let model = leader_model(manifest::caps(host.reader.harness()), config["model"].as_str());
                let request = catalog::Request::Create(catalog::Create::Named {
                    instance_ref: config["instance"]
                        .as_str()
                        .filter(|instance| !instance.is_empty())
                        .unwrap_or(&host.instance_ref)
                        .to_owned(),
                    name: format!("wf_{id}_leader"),
                    title: Some(format!("Workflow leader · {id}")),
                    recover_only: false,
                    cwd: config["cwd"]
                        .as_str()
                        .filter(|cwd| !cwd.is_empty())
                        .unwrap_or(&host.cwd)
                        .to_owned(),
                    model,
                    reasoning_effort: None,
                    service_tier: None,
                });
                let created = host
                    .create
                    .call(&host.identity, request)
                    .await
                    .and_then(|result| result.structured_content)
                    .and_then(|content| session_ref_from_create_content(&content));
                let Some((session_ref, native)) = created else {
                    // No leader session: the question falls to the human path.
                    let _ = application.jobs.update(&id, |job| {
                        let metadata = job.metadata.get_or_insert_with(|| json!({}));
                        if let Some(leader) = metadata["leader"].as_object_mut() {
                            leader.remove("creating");
                            leader.remove("inflight");
                        }
                        if let Some(result) =
                            job.result.as_mut().filter(|result| result.is_object())
                            && let Some(question) =
                                result["dispatch"][&call.key]["question"].as_object_mut()
                        {
                            question["state"] = json!("human");
                            question["notified"] = json!(false);
                        }
                    });
                    application.notify_human(&id);
                    application
                        .inflight
                        .lock()
                        .expect("workflow dispatch state is not poisoned")
                        .remove(&key);
                    return;
                };
                let _ = application.jobs.update(&id, |job| {
                    let metadata = job.metadata.get_or_insert_with(|| json!({}));
                    metadata["leader"]["created_child"] = json!(true);
                    metadata["leader"]["session_ref"] = json!(session_ref);
                    metadata["leader"]["native_session_id"] = json!(native);
                });
                Some((session_ref, native))
            };
            let _ = application.jobs.update(&id, |job| {
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                if let Some(leader) = metadata["leader"].as_object_mut() {
                    leader.remove("creating");
                }
            });
            let Some((session_ref, _native)) = session else {
                application
                    .inflight
                    .lock()
                    .expect("workflow dispatch state is not poisoned")
                    .remove(&key);
                return;
            };
            let question_id = question["id"].as_str().unwrap_or_default().to_owned();
            let child_context = dispatch["last_assistant"]
                .as_str()
                .unwrap_or(call.args["prompt"].as_str().unwrap_or_default());
            let message = leader_question_message(
                &id,
                None,
                step.as_str().unwrap_or("-"),
                dispatch["session_ref"].as_str().unwrap_or("unknown"),
                &ChildQuestion {
                    question: question["text"].as_str().unwrap_or_default().to_owned(),
                    options: serde_json::from_value(question["options"].clone())
                        .unwrap_or_default(),
                },
                child_context,
            );
            let request_key = format!("wf-leaderq:{id}:{}:{question_id}", call.key);
            let request = catalog::Request::Deliver(catalog::Deliver::Session {
                settings: None,
                session_ref: session_ref.clone(),
                message,
                attachments: None,
                mode: catalog::DeliveryMode::Start,
                request_key: request_key.clone(),
                sender: None,
                expected_turn: None,
            });
            let receipt = host.deliver.call(&host.identity, request).await;
            let landed = receipt.as_ref().is_some_and(|result| {
                result.is_error != Some(true) || delivery_may_have_landed(result)
            });
            let _ = application.jobs.update(&id, |job| {
                if !questions::current(job, &call.key, &dispatch) {
                    return;
                }
                if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                    let question = &mut result["dispatch"][&call.key]["question"];
                    if landed {
                        question["leader_dispatched"] = json!(true);
                        question["leader_turn"] = json!(native_delivery_id(
                            receipt.as_ref().expect("landed receipt exists")
                        ));
                        question["leader_last"] = Value::Null;
                    } else {
                        question["retry_at"] = json!(unix_ms().saturating_add(2_000));
                    }
                }
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                if let Some(leader) = metadata["leader"].as_object_mut() {
                    if landed {
                        leader["inflight"] = json!({"key": call.key, "id": question_id});
                    } else {
                        leader.remove("inflight");
                    }
                }
            });
            application
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned")
                .remove(&key);
        });
    }

    /// Watch the leader turn for one parked question and apply its verdict.
    pub(super) fn poll_leader(&self, id: &str, call: &PendingCall, dispatch: &Value) {
        let Some(host) = self.host.clone() else {
            return;
        };
        let key = format!("pollleader:{id}:{}", call.key);
        if !self.claim_ask_task(&key, id) {
            return;
        }
        let (id, call, dispatch) = (id.to_owned(), call.clone(), dispatch.clone());
        let application = self.clone_for_task();
        tokio::spawn(async move {
            let leader = application
                .jobs
                .get(&id)
                .ok()
                .flatten()
                .and_then(|job| job.metadata)
                .and_then(|metadata| leader_config(&metadata).cloned());
            let question = dispatch["question"].clone();
            let turn = question["leader_turn"].as_str().map(str::to_owned);
            let last = question["leader_last"].as_str().map(str::to_owned);
            let leader_session = leader
                .as_ref()
                .and_then(|leader| {
                    leader["native_session_id"]
                        .as_str()
                        .or(leader["session_ref"].as_str())
                })
                .map(str::to_owned);
            let Some(native) = leader_session else {
                application
                    .inflight
                    .lock()
                    .expect("workflow dispatch state is not poisoned")
                    .remove(&key);
                return;
            };
            let reader = host.reader.clone();
            let observed = tokio::task::spawn_blocking(move || {
                reader.observe(&native, turn.as_deref(), last.as_deref())
            })
            .await
            .unwrap_or_else(|_| AskObservation {
                read_error: Some(WorkflowReadError::ConnectionUnavailable),
                ..AskObservation::default()
            });
            if let Ok(Some(completion)) = observed.outcome {
                application
                    .settle_leader_answer(&id, &call, &dispatch, &question, completion, host)
                    .await;
            }
            application
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned")
                .remove(&key);
        });
    }

    /// Apply the leader's verdict on a child question: answer the child,
    /// escalate to the human, or ask the leader to reformat once.
    pub(super) async fn settle_leader_answer(
        &self,
        id: &str,
        call: &PendingCall,
        dispatch: &Value,
        question: &Value,
        completion: WorkflowCompletion,
        host: Arc<WorkflowHost>,
    ) {
        let match_key = format!("{}:{}", id, call.key);
        let inflight: Option<Value> = self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .and_then(|job| job.metadata)
            .map(|metadata| metadata["leader"]["inflight"].clone());
        if inflight
            .as_ref()
            .and_then(|inflight| inflight["key"].as_str())
            != Some(call.key.as_str())
        {
            return;
        }
        match parse_leader_answer(&completion.text) {
            Some(LeaderAnswer::Reply(answer)) => {
                if self
                    .deliver_answer(
                        id,
                        call,
                        dispatch,
                        question,
                        "the workflow leader",
                        &answer,
                        &host,
                    )
                    .await
                {
                    self.push_event(id, json!({"kind": "answer", "value": {"id": question["id"], "source": "leader"}}));
                }
            }
            Some(LeaderAnswer::Escalate(text)) => {
                self.escalate_question(id, call, question, Some(text));
            }
            None if question["attempts"].as_u64().unwrap_or(0) < 1 => {
                // One reformat ask before the question reaches the human.
                let session_ref = self
                    .jobs
                    .get(id)
                    .ok()
                    .flatten()
                    .and_then(|job| job.metadata)
                    .map(|metadata| metadata["leader"]["session_ref"].clone());
                let Some(session_ref) = session_ref.as_ref().and_then(Value::as_str) else {
                    self.escalate_question(id, call, question, None);
                    return;
                };
                let request_key = format!("{match_key}:leaderfix");
                let request = catalog::Request::Deliver(catalog::Deliver::Session {
                    settings: None,
                    session_ref: session_ref.to_owned(),
                    message: "Your reply was not the expected JSON. Answer with ONLY JSON {\"answer\": \"...\"} or {\"escalate\": \"question for the human\"}.".into(),
                    attachments: None,
                    mode: catalog::DeliveryMode::Start,
                    request_key: request_key.clone(),
                    sender: None,
                    expected_turn: None,
                });
                let receipt = host.deliver.call(&host.identity, request).await;
                let landed = receipt.as_ref().is_some_and(|result| {
                    result.is_error != Some(true) || delivery_may_have_landed(result)
                });
                if landed {
                    let _ = self.jobs.update(id, |job| {
                        if !questions::current(job, &call.key, dispatch) {
                            return;
                        }
                        if let Some(result) =
                            job.result.as_mut().filter(|result| result.is_object())
                        {
                            let question = &mut result["dispatch"][&call.key]["question"];
                            question["attempts"] =
                                json!(question["attempts"].as_u64().unwrap_or(0) + 1);
                            question["leader_turn"] = json!(native_delivery_id(
                                receipt.as_ref().expect("landed receipt exists")
                            ));
                            question["leader_last"] = json!(completion.message_id);
                        }
                    });
                } else {
                    self.escalate_question(id, call, question, None);
                }
            }
            None => self.escalate_question(id, call, question, Some(completion.text.clone())),
        }
    }

    /// Hand a parked question to the human: one callback message and a
    /// `workflow answer` surface in status.
    pub(super) fn escalate_question(
        &self,
        id: &str,
        call: &PendingCall,
        question: &Value,
        from_leader: Option<String>,
    ) {
        let escalated = from_leader.is_some();
        let _ = self.jobs.update(id, |job| {
            let metadata = job.metadata.get_or_insert_with(|| json!({}));
            if let Some(leader) = metadata["leader"].as_object_mut() {
                leader.remove("inflight");
            }
            if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                let stored = &mut result["dispatch"][&call.key]["question"];
                if stored["state"] != "human" {
                    stored["state"] = json!("human");
                    stored["notified"] = json!(false);
                }
                if let Some(text) = from_leader {
                    stored["escalation"] = json!(text);
                }
            }
            if !metadata["events"].is_array() {
                metadata["events"] = json!([]);
            }
            metadata["events"]
                .as_array_mut()
                .expect("events is an array")
                .push(json!({
                    "kind": "escalate",
                    "value": {"id": question["id"], "from": escalated.then_some("leader")},
                }));
        });
        self.notify_human(id);
    }
}
