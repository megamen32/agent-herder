use super::*;
use crate::error::{FAST_AGENT_LEGACY_INTERRUPTION, FAST_AGENT_RESTART_UNAVAILABLE};

// A matched, terminal restart failure is proof of what happened to the ask,
// even if Herder did not observe it before the wall-clock deadline.
fn confirmed_restart_failure(observed: &AskObservation) -> bool {
    observed.terminal_turn
        && observed.read_error.is_none()
        && matches!(
            observed.outcome.as_ref().err().map(String::as_str),
            Some(FAST_AGENT_LEGACY_INTERRUPTION | FAST_AGENT_RESTART_UNAVAILABLE)
        )
}

#[test]
fn only_confirmed_restart_failure_takes_precedence_over_the_wall_deadline() {
    for (terminal_turn, read_error, error, expected) in [
        (true, None, FAST_AGENT_LEGACY_INTERRUPTION, true),
        (true, None, FAST_AGENT_RESTART_UNAVAILABLE, true),
        (false, None, FAST_AGENT_RESTART_UNAVAILABLE, false),
        (true, Some(WorkflowReadError::Timeout), FAST_AGENT_RESTART_UNAVAILABLE, false),
        (true, None, "delivery outcome unknown", false),
    ] {
        let observed = AskObservation {
            terminal_turn,
            read_error,
            outcome: Err(error.into()),
            ..AskObservation::default()
        };
        assert_eq!(confirmed_restart_failure(&observed), expected, "{observed:?}");
    }
}

impl WorkflowApplication {
    pub(super) fn poll_local(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        dispatch: &Value,
        native_session_id: &str,
    ) {
        let Some(host) = self.host.clone() else {
            return;
        };
        let native = native_session_id.to_owned();
        let key = format!("poll:{id}:{}", call.key);
        if !self.claim_ask_task(&key, id) {
            return;
        }
        let (id, source, journal, call, dispatch) = (
            id.to_owned(),
            source.to_owned(),
            journal.clone(),
            call.clone(),
            dispatch.clone(),
        );
        let application = self.clone_for_task();
        tokio::spawn(async move {
            let reader = host.reader.clone();
            let turn = dispatch["turn_id"].as_str().map(str::to_owned);
            let last = dispatch["last_message_id"].as_str().map(str::to_owned);
            let observed = tokio::task::spawn_blocking(move || {
                reader.observe(&native, turn.as_deref(), last.as_deref())
            })
            .await
            .unwrap_or_else(|_| AskObservation {
                read_error: Some(WorkflowReadError::ConnectionUnavailable),
                ..AskObservation::default()
            });
            application
                .apply_ask_observation(&id, &source, &journal, &call, &dispatch, observed, super::ask_accepted::ChildTurn::Unknown, host)
                .await;
            application.finish_host_operation(&key);
        });
    }

    pub(super) fn claim_ask_task(&self, key: &str, id: &str) -> bool {
        let mut inflight = self
            .inflight
            .lock()
            .expect("workflow dispatch state is not poisoned");
        if inflight.contains_key(key) {
            return false;
        }
        inflight.insert(key.to_owned(), id.to_owned());
        true
    }

    pub(super) async fn apply_ask_observation(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        dispatch: &Value,
        observed: AskObservation,
        turn: super::ask_accepted::ChildTurn,
        host: Arc<WorkflowHost>,
    ) {
        let current = self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .is_some_and(|job| poll_matches(&job, &call.key, dispatch));
        if !current {
            crate::application::log_queue::line(format!("[workflow {id}] discarded stale poll for {}", call.key));
            return;
        }
        if let Some(answer) = &observed.opencode_answer_model
            && observed.read_error.is_none()
            && matches!(&observed.outcome, Ok(Some(_)))
        {
            self.record_opencode_answer(id, &call.key, dispatch, answer, unix_ms());
        }
        let remote_wait = if let Some(error) =
            wall_timeout(call, dispatch).filter(|_| !confirmed_restart_failure(&observed))
        {
            if observed.terminal_turn {
                self.fail_ask_with_retry(id, source, journal, call, &error, true, Some(dispatch));
            }
            !observed.terminal_turn
        } else if let Some(error) = observed.read_error {
            self.record_ask_read_error(id, source, journal, call, dispatch, error);
            false
        } else {
            let dispatch = self.record_ask_activity(id, &call.key, dispatch, &observed);
            if self.follow_form(id, call, &dispatch, &observed) {
                return;
            }
            match observed.outcome {
                Ok(Some(ref answer)) => {
                    self.settle_agent_answer(id, source, journal, call, &dispatch, answer, host)
                        .await
                }
                Ok(None) => match super::ask_accepted::when_quiet(&dispatch, turn, unix_ms())
                    .map(super::ask_accepted::AtTimeout::Complete)
                    .unwrap_or_else(|| super::ask_accepted::at_timeout(&dispatch, ask_timeout(call, &dispatch).as_deref(), turn))
                {
                    super::ask_accepted::AtTimeout::Wait => {}
                    // The prompt is in the child's chat: end the ask by what the chat holds, never by sending it again.
                    super::ask_accepted::AtTimeout::Complete(answer) => self.settle_agent_answer(id, source, journal, call, &dispatch, &answer, host).await,
                    super::ask_accepted::AtTimeout::NoAnswer(error) => self.fail_ask_with_retry(id, source, journal, call, &error, false, Some(&dispatch)),
                    super::ask_accepted::AtTimeout::Continue => self.poll_ask_timeout(id, source, journal, call, &dispatch, &host),
                },
                Err(ref error) => self.fail_ask_with_retry(
                    id,
                    source,
                    journal,
                    call,
                    error,
                    true,
                    Some(&dispatch),
                ),
            }
            matches!(observed.outcome, Ok(None))
        };
        if remote_wait && (dispatch["remote"] == true || super::ask_accepted::reconcile::observation_present(dispatch)) {
            tokio::time::sleep(Duration::from_millis(REMOTE_POLL_MS)).await;
        }
    }

    pub(super) fn ask_pending(&self, id: &str, key: &str) -> bool {
        self.jobs.get(id).ok().flatten().is_some_and(|job| {
            job.state == JobState::Waiting
                && job.result.is_some_and(|result| {
                    result["pending"]
                        .as_array()
                        .is_some_and(|pending| pending.iter().any(|entry| entry["key"] == key))
                })
        })
    }

    /// Remember once when a sent ask was first seen past its wall clock limit.
    pub(super) fn note_expiry(&self, id: &str, key: &str, dispatch: &Value) {
        if dispatch["dispatched"] != true || dispatch["terminal_turn"] == true || dispatch["expiry_seen_at"].is_u64() {
            return;
        }
        let _ = self.jobs.update(id, |job| {
            if let Some(dispatch) = job.result.as_mut().and_then(|result| result["dispatch"].get_mut(key))
                && dispatch.is_object()
                && !dispatch["expiry_seen_at"].is_u64()
            {
                dispatch["expiry_seen_at"] = json!(unix_ms());
            }
        });
    }

    pub(super) fn stop_expired_ask(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        dispatch: &Value,
        error: String,
    ) {
        if super::ask_accepted::reconcile::observation_present(dispatch) {
            // An observed message is not authorization to interrupt a native turn.
            self.fail_ask_with_retry(id, source, journal, call, &error, false, Some(dispatch));
            return;
        }
        if self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .and_then(|job| job.result)
            .and_then(|result| result["dispatch"][&call.key]["stop_retry_at"].as_u64())
            .is_some_and(|next| next > unix_ms())
        {
            return;
        }
        let Some(host) = &self.host else { return };
        let Some(port) = (if dispatch["remote"] == true {
            FLEET.get()
        } else {
            host.reads.get().or(Some(&host.deliver))
        })
        .cloned() else {
            return;
        };
        let Some(session_ref) = dispatch["session_ref"].as_str() else {
            return;
        };
        let request_key = dispatch["delivery_key"]
            .as_str()
            .map_or_else(|| format!("{id}:{}", call.key), str::to_owned);
        // Name the delivery: a late stop must not reach a newer turn of the same chat.
        let expected_delivery_key = dispatch["idle_delivery_key"]
            .as_str()
            .map_or_else(|| request_key.clone(), str::to_owned);
        let key = format!("stop:{id}:{}", call.key);
        if !self.claim_ask_task(&key, id) {
            return;
        }
        let application = self.clone_for_task();
        let identity = host.identity.clone();
        let request = catalog::Request::Stop(catalog::Stop::Stop {
            session_ref: session_ref.into(),
            request_key,
            expected_delivery_key: Some(expected_delivery_key),
        });
        let (id, source, journal, call, expected) = (
            id.to_owned(),
            source.to_owned(),
            journal.clone(),
            call.clone(),
            dispatch.clone(),
        );
        tokio::spawn(async move {
            let confirmed = port
                .call(&identity, request)
                .await
                .filter(|result| result.is_error != Some(true))
                .and_then(|result| result.structured_content)
                .is_some_and(|content| {
                    content["native_interrupt"] == "acknowledged"
                        || content["outcome"] == "confirmed"
                });
            let _ = application.jobs.update(&id, |job| {
                if !poll_matches(job, &call.key, &expected) {
                    return;
                }
                if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                    let dispatch = &mut result["dispatch"][&call.key];
                    if confirmed {
                        dispatch["terminal_turn"] = json!(true);
                    } else {
                        dispatch["stop_retry_at"] = json!(unix_ms().saturating_add(REMOTE_POLL_MS));
                    }
                }
            });
            if confirmed {
                application.fail_ask_with_retry(
                    &id,
                    &source,
                    &journal,
                    &call,
                    &error,
                    true,
                    Some(&expected),
                );
            }
            application.finish_host_operation(&key);
        });
    }

    /// Poll a child session on another instance through the fleet port. One
    /// poll per call is in flight, and a silent child is asked again after
    /// `REMOTE_POLL_MS`.
    pub(super) fn poll_remote(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        dispatch: &Value,
    ) {
        let Some(host) = self.host.as_ref() else { return; };
        let observed_only = super::ask_accepted::reconcile::observation_present(dispatch);
        if observed_only && super::ask_accepted::reconcile::observed_prompt(dispatch).is_none() {
            self.fail_ask_with_retry(id, source, journal, call,
                "observed delivery evidence is no longer valid; not sent again", false, Some(dispatch));
            return;
        }
        let port = if dispatch["remote"] == true { FLEET.get() } else if observed_only { host.reads.get() } else { None };
        let Some(port) = port else {
            if observed_only {
                self.fail_ask_with_retry(id, source, journal, call,
                    "observed prompt cannot be read; not sent again", false, Some(dispatch));
            }
            return;
        };
        self.poll_remote_through(port, id, source, journal, call, dispatch);
    }

    /// `poll_remote` with the port that reaches the child.
    pub(super) fn poll_remote_through(
        &self,
        port: &Arc<dyn ApplicationPort>,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        dispatch: &Value,
    ) {
        let Some(host) = self.host.as_ref() else { return; };
        let observed_prompt = super::ask_accepted::reconcile::observed_prompt(dispatch).map(str::to_owned);
        let observed_only = super::ask_accepted::reconcile::observation_present(dispatch);
        let Some(session_ref) = dispatch["session_ref"].as_str().map(str::to_owned) else {
            return;
        };
        if dispatch["read_retry_at"].as_u64().is_some_and(|next| next > unix_ms()) {
            return;
        }
        let inflight_key = format!("poll:{id}:{}", call.key);
        let pace = {
            let paces = self.remote_paces.lock().expect("workflow poll paces are not poisoned");
            RemotePace::of(paces.get(&inflight_key).map(|(_, pace)| pace), &session_ref, dispatch["turn_id"].as_str())
        };
        if !observed_only && !pace.is_due(unix_ms()) {
            return;
        }
        if !self.claim_ask_task(&inflight_key, id) {
            return;
        }
        let application = self.clone_for_task();
        let (port, host) = (Arc::clone(port), Arc::clone(host));
        let (id, source, journal, call) = (
            id.to_owned(),
            source.to_owned(),
            journal.clone(),
            call.clone(),
        );
        let dispatch = dispatch.clone();
        let last_message_id = dispatch["last_message_id"].as_str().map(str::to_owned);
        tokio::spawn(async move {
            let read = |request| {
                let port = Arc::clone(&port);
                let identity = host.identity.clone();
                async move {
                    port
                        .call(&identity, request)
                        .await
                        .filter(|result| !observed_only || result.is_error != Some(true))
                        .and_then(|result| result.structured_content)
                        .unwrap_or(Value::Null)
                }
            };
            let cursor = dispatch["turn_id"].as_str().map_or_else(
                || WORKFLOW_TURN_CURSOR.into(),
                |turn| format!("{WORKFLOW_TURN_CURSOR}:{turn}"),
            );
            let (messages, cursor_refused) = if observed_only {
                (read(catalog::Request::Session(catalog::Session::Messages {
                    session_ref:session_ref.clone(),cursor:None,
                    last: None,
                })).await, false)
            } else {
                read_remote_workflow_messages(&read, &session_ref, cursor, !pace.cursor_refused).await
            };
            let evidence_current = !observed_only || super::ask_accepted::reconcile::reconcile(
                &dispatch["ask_delivery_baseline"], &messages, unix_ms()
            ).is_some_and(|observed| observed == dispatch["observed_delivery"]);
            let status = if !evidence_current || messages.get("observation").is_some() || messages.get("code").is_some()
            {
                Value::Null
            } else {
                read(catalog::Request::Session(catalog::Session::Status {
                    include_limit: None,
                    session_ref,
                }))
                .await
            };
            let turn_id = dispatch["turn_id"].as_str().map(str::to_owned)
                .or_else(|| super::sent_prompt::sent_prompt(&messages, &dispatch["sent_prompt"]));
            // Whether the turn runs, as the child's own status says (None: it says nothing, e.g. a chat with no tab).
            let turn = super::ask_accepted::child_turn(&status, dispatch["dispatched_at"].as_u64().unwrap_or(u64::MAX));
            let mut observed = AskObservation {
                opencode_answer_model: None,
                native_question: None,
                activity: (evidence_current && !messages.is_null()).then(|| {
                    digest(
                        json!([
                            status["status"],
                            status["lastActivityAt"],
                            status["counts"],
                            messages["page"]["messages"],
                            messages["messages"]
                        ])
                        .to_string()
                        .as_bytes(),
                    )
                }),
                last_assistant: (!observed_only).then(|| reply_for_ask(&messages, turn_id.as_deref())).flatten(),
                terminal_turn: !observed_only && super::ask_accepted::turn_ended(&status),
                read_error: remote_read_error(&messages),
                outcome: if observed_only {
                    if evidence_current {
                        super::remote_poll::remote_observed_answer(&status, &messages, last_message_id.as_deref(),
                            observed_prompt.as_deref().expect("validated observed prompt"))
                    } else { Ok(None) }
                } else {
                    remote_answer(&status, &messages, last_message_id.as_deref(), turn_id.as_deref())
                },
            };
            if !observed_only && let Ok(Some(answer)) = &observed.outcome {
                observed.opencode_answer_model = super::opencode_model_quota::remote_answer_model(
                    &messages, turn_id.as_deref(), &answer.message_id,
                );
            }
            if observed_only {
                observed.last_assistant = observed.outcome.as_ref().ok()
                    .and_then(|answer| answer.as_ref().map(|answer| answer.text.clone()));
            }
            if !observed_only && let Some(native) = messages.get("observation") {
                observed = if dispatch["turn_id"]
                    .as_str()
                    .is_none_or(|id| messages["workflow_turn"] == id)
                {
                    serde_json::from_value(native.clone()).unwrap_or_default()
                } else {
                    AskObservation::default()
                };
                if observed.outcome.as_ref().is_ok_and(|answer| {
                    answer.as_ref().is_some_and(|answer| {
                        Some(answer.message_id.as_str()) == last_message_id.as_deref()
                    })
                }) {
                    observed.outcome = Ok(None);
                }
            }
            if !observed_only {
                let now = unix_ms();
                let pace = pace.after(observed.activity.as_deref(), cursor_refused, observed.read_error.is_some(), now);
                keep_pace(&mut application.remote_paces.lock().expect("workflow poll paces are not poisoned"), &inflight_key, pace, now);
            }
            application
                .apply_ask_observation(&id, &source, &journal, &call, &dispatch, observed, turn, host)
                .await;
            application.finish_host_operation(&inflight_key);
        });
    }

    #[cfg(test)]
    pub(super) fn end_remote_pauses(&self) {
        for (_, pace) in self.remote_paces.lock().unwrap().values_mut() {
            *pace = std::mem::take(pace).after(None, false, true, 0);
        }
    }
}
