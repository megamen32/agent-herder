use super::*;

fn empty_plain_answer(dispatch: &Value, text: &str) -> bool {
    !dispatch["schema"].is_object() && text.trim().is_empty()
}

/// Every poll reads the turn that asked again: one question, once.
fn already_parked(question: &Value, message_id: &str) -> bool {
    question["message_id"] == message_id
}

#[test]
fn a_question_is_new_unless_the_same_message_asked_it() {
    for (question, parked) in [
        (json!({"id": "q1", "message_id": "m1"}), true),
        (json!({"id": "q1", "message_id": "m0"}), false),
        (Value::Null, false),
    ] {
        assert_eq!(already_parked(&question, "m1"), parked, "{question}");
    }
}

#[test]
fn only_empty_plain_answers_fail_before_schema_validation() {
    for (dispatch, text, expected) in [
        (json!({}), "", true),
        (json!({}), "  ", true),
        (json!({}), "ok", false),
        (json!({"schema": {}}), "", false),
    ] {
        assert_eq!(empty_plain_answer(&dispatch, text), expected);
    }
}

impl WorkflowApplication {
    pub(super) async fn settle_agent_answer(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        dispatch: &Value,
        completion: &WorkflowCompletion,
        host: Arc<WorkflowHost>,
    ) {
        self.confirm_repair_worker(id, &call.key);
        if let Some(error) = wall_timeout(call, dispatch) {
            self.fail_ask_with_retry(id, source, journal, call, &error, true, Some(dispatch));
            return;
        }
        if empty_plain_answer(dispatch, &completion.text) {
            self.fail_ask_with_retry(
                id, source, journal, call, "model answered with an empty text", true, Some(dispatch),
            );
            return;
        }
        let value = match dispatch["schema"].as_object() {
            Some(_) => match parse_structured_with_constraint(
                &completion.text,
                &dispatch["schema"],
                call.args.get("schema_constraint"),
            ) {
                Ok(value) => value,
                Err(errors) => {
                    if super::ask_accepted::reconcile::observation_present(dispatch) {
                        self.fail_ask_with_retry(id, source, journal, call,
                            "schema_mismatch: observed answer did not match; no correction sent",
                            false, Some(dispatch));
                        return;
                    }
                    let attempts = dispatch["schema_attempts"].as_u64().unwrap_or(0);
                    let retries = dispatch["schema_retries"].as_u64().unwrap_or(2);
                    let fail_schema_correction = |error: &str| {
                        self.fail_ask_with_retry(
                            id,
                            source,
                            journal,
                            call,
                            error,
                            true,
                            Some(dispatch),
                        );
                    };
                    if attempts >= retries {
                        fail_schema_correction(&format!("schema_mismatch: {}", errors.join("; ")));
                        return;
                    }
                    let Some(session_ref) = dispatch["session_ref"].as_str() else {
                        fail_schema_correction(
                            "schema_mismatch: child session reference is missing",
                        );
                        return;
                    };
                    let deliver_port = if dispatch["remote"] == true {
                        FLEET.get()
                    } else {
                        Some(&host.deliver)
                    };
                    let Some(deliver_port) = deliver_port else {
                        fail_schema_correction("schema_mismatch: child instance is unreachable");
                        return;
                    };
                    let next_attempt = attempts + 1;
                    let is_codex = dispatch["is_codex"].as_bool().unwrap_or_else(|| {
                        native_dispatch(
                            call.args["harness"].as_str(),
                            dispatch["remote"].as_bool().unwrap_or(false),
                        )
                    });
                    let mut message = format!(
                        "Your answer did not match the schema: {}. Reply with only the corrected JSON.",
                        errors.join("; ")
                    );
                    if !is_codex {
                        message.push_str(" Schema: ");
                        message.push_str(&dispatch["schema"].to_string());
                    }
                    let settings = (dispatch["schema"].is_object() && is_codex).then(|| {
                        crate::domain::turn_settings::TurnSettings {
                            model: None,
                            reasoning_effort: dispatch["effort"].as_str().map(str::to_owned),
                            service_tier: None,
                            output_schema: Some(dispatch["schema"].clone()),
                        }
                    });
                    let is_active = |job: &JobRecord| poll_matches(job, &call.key, dispatch);
                    let mut claimed = false;
                    let saved = self.jobs.update(id, |job| {
                        if is_active(job) {
                            job.result.as_mut().expect("active poll has result")["dispatch"]
                                [&call.key]["correction_claim"] = json!(next_attempt);
                            claimed = true;
                        }
                    });
                    if saved.is_err() || !claimed {
                        return;
                    }
                    tokio::task::yield_now().await;
                    let mut deliver = false;
                    let checked = self.jobs.update(id, |job| {
                        if is_active(job)
                            && job.result.as_ref().is_some_and(|result| {
                                result["dispatch"][&call.key]["correction_claim"]
                                    == json!(next_attempt)
                            })
                        {
                            deliver = true;
                        }
                    });
                    if checked.is_err() || !deliver {
                        return;
                    }
                    let request = catalog::Request::Deliver(catalog::Deliver::Session {
                        settings,
                        session_ref: session_ref.to_owned(),
                        message,
                        attachments: None,
                        mode: catalog::DeliveryMode::Start,
                        request_key: format!("{id}:{}:schema:{next_attempt}", call.key),
                        sender: None,
                        expected_turn: None,
                    });
                    let Some(receipt) = deliver_port.call(&host.identity, request).await else {
                        fail_schema_correction("schema correction delivery unsupported");
                        return;
                    };
                    if receipt.is_error == Some(true) && !delivery_may_have_landed(&receipt) {
                        fail_schema_correction("schema correction delivery failed");
                        return;
                    }
                    let _ = self.jobs.update(id, |job| {
                        if !is_active(job) {
                            return;
                        }
                        let mut result = job.result.clone().unwrap_or_else(|| json!({}));
                        result["dispatch"][&call.key]["schema_attempts"] = json!(next_attempt);
                        result["dispatch"][&call.key]["last_activity_at"] = json!(unix_ms());
                        result["dispatch"][&call.key]["turn_id"] =
                            json!(native_delivery_id(&receipt));
                        result["dispatch"][&call.key]["terminal_turn"] = json!(false);
                        result["dispatch"][&call.key]["awaiting_receipt"] =
                            json!(delivery_requires_receipt(&receipt));
                        result["dispatch"][&call.key]["delivery_key"] =
                            json!(format!("{id}:{}:schema:{next_attempt}", call.key));
                        // The new delivery replaces a probe whose receipt never came.
                        result["dispatch"][&call.key]["idle_delivery_key"] = Value::Null;
                        result["dispatch"][&call.key]["last_message_id"] =
                            json!(completion.message_id);
                        job.result = Some(result);
                        job.state = JobState::Waiting;
                    });
                    return;
                }
            },
            None => {
                // A question ends the turn without resolving the ask: the
                // answer comes later, as a new turn in the same session.
                if dispatch["questions"] == true
                    && let Some(question) = parse_question(completion.text.trim())
                {
                    if super::ask_accepted::reconcile::observation_present(dispatch) {
                        self.fail_ask_with_retry(id, source, journal, call,
                            "observed answer is a question; no native continuation authorized",
                            false, Some(dispatch));
                        return;
                    }
                    self.record_child_question(id, call, dispatch, &completion.message_id, question, Value::Null);
                    return;
                }
                serde_json::from_str(&completion.text)
                    .unwrap_or(Value::String(completion.text.clone()))
            }
        };
        let _ = self.jobs.update(id, |job| {
            if !poll_matches(job, &call.key, dispatch) {
                return;
            }
            if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                let dispatch = &mut result["dispatch"][&call.key];
                if let Ok(key) = serde_json::from_value::<SlotKey>(dispatch["slot"].take()) {
                    self.slots
                        .lock()
                        .expect("workflow slots are not poisoned")
                        .feedback(key, ModelSlots::maximum(), false);
                }
            }
        });
        let mut completed = journal.clone();
        stamp_journal(
            &mut completed,
            call,
            JournalValue::Ok {
                ok: true,
                value,
                rev: 0,
                issued_rev: 0,
            },
        );
        let settled = self.spawn_advance_from_poll(
            id.to_owned(),
            source.to_owned(),
            completed,
            call.key.clone(),
            dispatch.clone(),
            Some(completion.message_id.clone()),
        );
        if settled {
            archive_child(id, call, dispatch, &host);
        }
    }

    /// Park a child question: record it durably, route it to the leader (or
    /// straight to the human without one), and keep the ask pending. `form` is
    /// the child's own open question, when it waits inside its turn for it.
    pub(super) fn record_child_question(
        &self,
        id: &str,
        call: &PendingCall,
        dispatch: &Value,
        message_id: &str,
        question: ChildQuestion,
        form: Value,
    ) {
        let mut routed_human = false;
        let saved = self.jobs.update(id, |job| {
            let parked = job.result.as_ref().map(|result| &result["dispatch"][&call.key]["question"]);
            if !poll_matches(job, &call.key, dispatch) || parked.is_some_and(|parked| already_parked(parked, message_id)) {
                return;
            }
            let to_leader = leader_config(job.metadata.as_ref().unwrap_or(&Value::Null)).is_some();
            let metadata = job.metadata.get_or_insert_with(|| json!({}));
            let seq = metadata["question_seq"].as_u64().unwrap_or(0) + 1;
            metadata["question_seq"] = json!(seq);
            routed_human = !to_leader;
            if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                let dispatch = &mut result["dispatch"][&call.key];
                dispatch["question"] = json!({
                    "id": format!("q{seq}"),
                    "text": question.question,
                    "options": question.options,
                    "asked_at": unix_ms(),
                    "state": if to_leader { "leader" } else { "human" },
                    "message_id": message_id,
                    "form": form,
                    "attempts": 0,
                    "notified": !to_leader,
                });
                dispatch["last_activity_at"] = json!(unix_ms());
            }
            if !metadata["events"].is_array() {
                metadata["events"] = json!([]);
            }
            metadata["events"]
                .as_array_mut()
                .expect("events is an array")
                .push(json!({
                    "kind": "question",
                    "value": {
                        "key": call.key, "id": format!("q{seq}"), "text": question.question,
                        "to": if to_leader { "leader" } else { "human" },
                    }
                }));
        });
        if saved.is_err() {
            return;
        }
        if routed_human {
            self.notify_human(id);
        }
    }

    /// One leader turn at a time per run; the tick routes the next question
    /// only after the leader answered or escalated the current one.
    pub(super) fn drive_question(&self, id: &str, call: &PendingCall, dispatch: &Value) {
        let question = &dispatch["question"];
        if question["state"] != "leader" {
            return;
        }
        if question["leader_turn"].is_null() && question["leader_dispatched"] != true {
            if question["retry_at"]
                .as_u64()
                .is_some_and(|next| next > unix_ms())
            {
                return;
            }
            // Claim the leader synchronously so concurrent questions queue up.
            let mut claimed = false;
            let saved = self.jobs.update(id, |job| {
                if !questions::next(job, &call.key, dispatch) {
                    return;
                }
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                if metadata["leader"]["inflight"].is_object()
                    || metadata["leader"]["creating"] == true
                {
                    return;
                }
                metadata["leader"]["inflight"] = json!({"key": call.key, "id": question["id"]});
                claimed = true;
            });
            if saved.is_err() || !claimed {
                return;
            }
            self.route_leader_question(id, call, dispatch);
        } else {
            self.poll_leader(id, call, dispatch);
        }
    }
}

/// Best effort beside the run: the answer is saved already, and a session that
/// could not be archived only spends as before.
fn archive_child(id: &str, call: &PendingCall, dispatch: &Value, host: &Arc<WorkflowHost>) {
    let port = if dispatch["remote"] == true { FLEET.get() } else { host.reads.get() };
    let (Some(port), identity) = (port.cloned(), host.identity.clone()) else { return };
    // An ask to another instance need not name its harness.
    let harness = dispatch["child_instance"].as_str().and_then(|instance| port.instance_harness(instance));
    let named = harness.as_deref().or(dispatch["harness"].as_str());
    let ask = format!("{id}:{}", call.key);
    let caps = manifest::caps(named.unwrap_or_default());
    let Some(request) = ask_target::archive_answered(dispatch, caps, &ask) else { return };
    tokio::spawn(async move {
        let archived = port.call(&identity, request).await.is_some_and(|result| result.is_error != Some(true));
        if !archived {
            crate::application::log_queue::line(format!("[workflow {ask}] finished child was not archived"));
        }
    });
}
