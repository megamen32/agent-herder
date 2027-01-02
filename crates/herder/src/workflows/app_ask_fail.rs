use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum StartFailureEvidence {
    Unknown,
    NoEffect,
    OwnerCreateRefused,
}

impl StartFailureEvidence {
    pub(super) fn from_create(content: &Value) -> Self {
        if !create_effect_is_none(content) {
            Self::Unknown
        } else if content["code"] == "owner_adapter_unavailable" {
            Self::OwnerCreateRefused
        } else {
            Self::NoEffect
        }
    }
}

#[test]
fn an_owner_create_refusal_requires_explicit_no_effect() {
    use StartFailureEvidence::*;
    for (response, expected) in [
        (json!({"code": "owner_adapter_unavailable", "effect": "none"}), OwnerCreateRefused),
        (json!({"code": "owner_adapter_unavailable", "effect": "unknown"}), Unknown),
        (json!({"code": "owner_adapter_unavailable"}), Unknown),
        (json!({"code": "unauthorized", "effect": "none"}), NoEffect),
        (json!({"message": "owner_adapter_unavailable", "effect": "none"}), NoEffect),
    ] {
        assert_eq!(StartFailureEvidence::from_create(&response), expected, "{response}");
    }
}

impl WorkflowApplication {
    /// Persist exact non-retryable admission even if STOP arrived mid-send.
    /// Returns true only for a saved admission whose ask may still conclude;
    /// during cancellation retain the evidence without scheduling continuation.
    pub(super) fn save_failed_admission(&self,id:&str,call:&PendingCall,generation:u64,request_key:&str,failure:&Value,readback:bool)->bool {
        let mut continue_ask=false;
        let result=self.jobs.update(id,|job|{
            let waiting=job.state==JobState::Waiting;
            if !waiting && job.state!=JobState::Cancelling {return;}
            if let Some(result)=job.result.as_mut().filter(|v|v.is_object()) {
                if !result["pending"].as_array().is_some_and(|pending| pending.iter().any(|entry| entry["key"]==call.key && entry["issued_rev"].as_u64().unwrap_or_default()==call.issued_rev)) {return;}
                if result["generations"][&call.key].as_u64().unwrap_or_default()!=generation {return;}
                let dispatch=&mut result["dispatch"][&call.key];
                if readback && dispatch["delivery_key"]!=request_key && dispatch["idle_delivery_key"]!=request_key {return;}
                if super::ask_accepted::record_terminal_admission(dispatch,failure) {
                    continue_ask=waiting;
                    dispatch["delivery_key"]=json!(request_key);
                    dispatch["admission_issued_rev"]=json!(call.issued_rev);
                    // Pin the host-authored evidence in the same store update.
                    // A concurrent terminal snapshot must not erase the only
                    // no-replay proof when its result becomes guest output.
                    let evidence=dispatch.clone();
                    if let Some(metadata)=job.metadata.get_or_insert_with(||json!({})).as_object_mut() {
                        let pinned=metadata.entry("non_retryable_admissions").or_insert_with(||json!({}));
                        if let Some(entries)=pinned.as_object_mut() {
                            entries.entry(call.key.clone()).or_insert(evidence);
                        }
                    }
                }
            }
        });
        result.is_ok() && continue_ask
    }

    pub(super) fn fail_ask(&self, id: &str, source: &str, journal: &Journal, call: &PendingCall, error: &str) {
        self.fail_ask_with_retry(id, source, journal, call, error, true, None);
    }

    pub(super) fn fail_ask_with_retry(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        error: &str,
        allow_retry: bool,
        expected: Option<&Value>,
    ) {
        self.finish_ask_failure(id, source, journal, call, error, allow_retry, expected, StartFailureEvidence::Unknown);
    }

    pub(super) fn finish_ask_failure(
        &self, id: &str, source: &str, journal: &Journal, call: &PendingCall,
        error: &str, allow_retry: bool, expected: Option<&Value>, evidence: StartFailureEvidence,
    ) {
        let allow_retry = allow_retry && call.args["mutating"] != true && super::ask_accepted::may_resend(expected);
        let owner_create_refused = evidence == StartFailureEvidence::OwnerCreateRefused;
        let proven_unsent = evidence != StartFailureEvidence::Unknown;
        let retry_here = allow_retry && !owner_create_refused;
        let class = classify(error);
        let now = unix_ms();
        // Delivery refusals may use bounded busy retries, but a proven owner-create
        // refusal must move to the next owner instead of retrying this owner.
        let busy = retry_here.then(|| {
            let started = self.jobs.get(id).ok().flatten().and_then(|job| job.result)
                .and_then(|result| result["dispatch"][&call.key]["started_at"].as_u64());
            super::busy_retry::busy_step(error, proven_unsent, call.args["attempt"].as_u64().unwrap_or(1),
                call.args["backoff_ms"].as_u64(), started.map_or(0, |started| now.saturating_sub(started)))
        }).flatten();
        let decision = if retry_here && error.starts_with(super::opencode_model_quota::EXHAUSTED) {
            // The route should move now, not spend the ordinary retry budget on a
            // skipped place. Only a last place with release enabled needs a wake-up.
            if call.args["has_fallback"] != true && call.args["release_long_quota"] == true {
                quota_reset_ms(error).map(RetryDecision::ReleaseLongQuota)
            } else {
                None
            }
        } else {
            match busy {
                Some(super::busy_retry::Busy::Wait(pause)) => {
                    Some(RetryDecision::RetryAt(now.saturating_add(pause)))
                }
                Some(super::busy_retry::Busy::GiveUp) => None,
                None => retry_here.then(|| retry_decision(call, class, error, now, id)),
            }
        };
        let (next_at, resets_at) = match decision {
            Some(RetryDecision::RetryAt(at)) => (Some(at), None),
            Some(RetryDecision::ReleaseLongQuota(at)) => (None, Some(at)),
            Some(RetryDecision::None) | None => (None, None),
        };
        // An expired first-letter retry reopens the item; it must not start another chat.
        let delivery_busy_expired = busy == Some(super::busy_retry::Busy::GiveUp)
            && error.starts_with("deliver failed: ");
        let class_label = match class {
            _ if busy.is_some() => "busy",
            AskError::Transient => "transient",
            AskError::Quota => "quota",
            AskError::Permanent => "permanent",
            AskError::SignIn => "sign_in",
        };
        let mut active = false;
        let mut unsent = false;
        let saved = self.jobs.update(id, |job| {
            if expected.is_none_or(|expected| poll_matches(job, &call.key, expected))
                && job.state == JobState::Waiting
                && let Some(result) = job.result.as_mut().filter(|result| result.is_object())
            {
                active = true;
                // Expiry can end a continuation before admission transfers the slot.
                if let Some(key) = call.args["continue_key"].as_str()
                    && release_predecessor_slot(&result["dispatch"][key], allow_retry, now)
                {
                    result["dispatch"][key]["slot"] = Value::Null;
                }
                let dispatch = &mut result["dispatch"][&call.key];
                // Guest retries have fresh call keys. Multiple dispatches under one key
                // instead mean recovery, where an earlier send may have landed.
                unsent = proven_unsent && dispatch["dispatched"] != true
                    && dispatch["attempts"] == 1
                    && dispatch["create_check_at"].is_null()
                    && !super::ask_accepted::reconcile::armed(dispatch)
                    // A session this ask made stays empty while its first letter waits for a busy node.
                    && (busy.is_some() || dispatch["session_ref"].is_null() || call.args["session"] == dispatch["session_ref"]);
                if has_status(error, "429")
                    && let Ok(key) = serde_json::from_value::<SlotKey>(dispatch["slot"].clone())
                {
                    self.slots
                        .lock()
                        .expect("workflow slots are not poisoned")
                        .feedback(key, ModelSlots::maximum(), true);
                }
                if next_at.is_none()
                    || dispatch["dispatched"] != true
                    || dispatch["terminal_turn"] == true
                {
                    dispatch["slot"] = Value::Null;
                }
                dispatch["last_error"] = json!(error);
                // When the place failed: a refused sign-in passes the place over for a while.
                dispatch["failed_at"] = json!(now);
                dispatch["next_at"] = json!(next_at);
                if next_at.is_some() {
                    dispatch["retrying"] = json!(class_label);
                    dispatch["attempt"] = json!(call.args["attempt"].as_u64().unwrap_or(1));
                }
            }
        });
        if saved.is_err() || !active {
            return;
        }
        let action = if !allow_retry || delivery_busy_expired {
            "fail"
        } else if owner_create_refused {
            // A new refusal must not erase the unknown outcome of an earlier dispatch.
            if unsent { "fallback" } else { "fail" }
        } else if next_at.is_some() {
            "retry"
        } else if busy.is_some() {
            "fallback"
        } else if error.starts_with("code: unsupported_model") {
            "model_fallback"
        } else if class != AskError::Permanent || error.starts_with("schema") || error.contains("account_not_allowed") {
            // An account the project does not take says nothing about the next place.
            "fallback"
        } else {
            "fail"
        };
        let mut failure = json!({
            "action": action,
            "error": error,
            "unsent": unsent,
            "busy": unsent && busy.is_some(),
        });
        if let Some(resets_at) = resets_at {
            failure["resetsAt"] = json!(resets_at);
        }
        let mut failed = journal.clone();
        stamp_journal(
            &mut failed,
            call,
            JournalValue::Err {
                ok: false,
                error: format!("workflow_ask:{failure}"),
                rev: 0,
                issued_rev: 0,
            },
        );
        if let Some(expected) = expected {
            self.spawn_advance_from_poll(
                id.to_owned(),
                source.to_owned(),
                failed,
                call.key.clone(),
                expected.clone(),
                None,
            );
        } else {
            self.spawn_advance(id.to_owned(), source.to_owned(), failed);
        }
    }

    pub(super) fn record_dispatch_attempt(&self, id: &str, call: &PendingCall, slot: Value) -> bool {
        let mut admitted = false;
        self.jobs
            .update(id, |job| {
                let Some(result) = job
                    .result
                    .as_mut()
                    .filter(|result| job.state == JobState::Waiting && result.is_object())
                else {
                    return;
                };
                let previous = call.args["continue_key"].as_str();
                let attempts = result["dispatch"][&call.key]["attempts"]
                    .as_u64()
                    .unwrap_or(0);
                if attempts >= 5 || super::ask_accepted::reconcile::armed(&result["dispatch"][&call.key]) {
                    return;
                }
                if let Some(key) = previous.filter(|key| result["dispatch"][key]["slot"] == slot) {
                    result["dispatch"][key]["slot"] = Value::Null;
                }
                let started_at = previous
                    .and_then(|key| result["dispatch"][key]["started_at"].as_u64())
                    .or_else(|| result["dispatch"][&call.key]["started_at"].as_u64())
                    .unwrap_or_else(unix_ms);
                let dispatch = &mut result["dispatch"][&call.key];
                dispatch["started_at"] = json!(started_at);
                dispatch["queued_for_slot"] = Value::Null;
                dispatch["slot"] = slot;
                dispatch["attempts"] = json!(attempts + 1);
                dispatch["dispatched"] = json!(false);
                // The refusal of an earlier delivery is not this attempt's: until it is recorded, the
                // attempt is in flight and its outcome unknown, so it must not read as not sent.
                dispatch["refusal"] = Value::Null;
                admitted = true;
            })
            .is_ok()
            && admitted
    }

    pub(super) fn poll_delivery_receipt(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        dispatch: &Value,
        generation: u64,
    ) {
        let Some(host) = &self.host else {
            return;
        };
        let port = if dispatch["remote"] == true {
            FLEET.get()
        } else {
            Some(&host.deliver)
        };
        let idle_key = idle_delivery_pending(dispatch).then(|| {
            dispatch["idle_delivery_key"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{id}:{}:idle", call.key))
        });
        let (Some(session_ref), Some(request_key)) = (
            dispatch["session_ref"].as_str(),
            idle_key
                .as_deref()
                .or_else(|| dispatch["delivery_key"].as_str()),
        ) else {
            return;
        };
        let deadline = idle_key
            .is_none()
            .then(|| delivery_receipt_deadline(call, dispatch))
            .flatten();
        use super::ask_accepted::reconcile::hand_out_readback;
        let hand_out_deadline = deadline.filter(|_| {
            hand_out_readback::applies(call, dispatch)
                && super::ask_accepted::delivery_uncertain(dispatch)
        });
        if hand_out_deadline.is_some() {
            if !hand_out_readback::read_due(dispatch, unix_ms()) {
                return;
            }
        } else if port.is_none() {
            return;
        }
        let inflight_key = format!("receipt:{id}:{}", call.key);
        {
            let mut inflight = self
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned");
            if inflight.contains_key(&inflight_key)
                || super::ask_accepted::reconcile::armed(dispatch)
                    && inflight.contains_key(&format!("{id}:{}", call.key)) {
                return;
            }
            inflight.insert(inflight_key.clone(), id.to_owned());
        }
        let application = self.clone_for_task();
        let (id, source, journal, call) = (
            id.to_owned(),
            source.to_owned(),
            journal.clone(),
            call.clone(),
        );
        let port = port.cloned();
        let identity = host.identity.clone();
        let request = catalog::Request::Deliver(catalog::Deliver::Receipt {
            session_ref: session_ref.to_owned(),
            request_key: request_key.to_owned(),
            reconcile: true,
        });
        let receipt_key = request_key.to_owned();
        let receipt_session = session_ref.to_owned();
        let expected_dispatch = dispatch.clone();
        let observation_port = if idle_key.is_none()
            && (hand_out_deadline.is_some() || dispatch["ask_delivery_baseline"].is_object())
        {
            if dispatch["remote"] == true { port.clone() } else { host.reads.get().cloned() }
        } else {
            None
        };
        tokio::spawn(async move {
            let response = if let Some(port) = port {
                let read = port.call(&identity, request);
                match (hand_out_deadline, deadline) {
                    // A slow receipt source must not starve the independent
                    // session read, even when the caller allowed a long wait.
                    (Some(_), _) => tokio::time::timeout(Duration::from_secs(20), read)
                        .await.ok().flatten(),
                    (_, Some(deadline)) => tokio::time::timeout(
                        Duration::from_millis(receipt_look_ms(deadline, unix_ms())), read,
                    ).await.ok().flatten(),
                    _ => read.await,
                }
            } else {
                None
            };
            let answered = response.is_some();
            let mut rejected_original = false;
            let mut proved_absent = false;
            let original_baseline = idle_key.is_none() && expected_dispatch["ask_delivery_baseline"].is_object();
            let strict = hand_out_deadline.is_some() || original_baseline;
            if let Some(content) = response.filter(|result| !strict || result.is_error != Some(true))
                .and_then(|result| result.structured_content)
                .filter(|content| !strict ||
                    super::ask_accepted::reconcile::coherent_receipt(content, &receipt_session, &receipt_key)) {
                if let Some(failure) = content.get("turn_failure").filter(|v| crate::error::admitted_turn_failure(v)
                    && (!strict || super::ask_accepted::reconcile::admitted_receipt(&content))) {
                    if application.save_failed_admission(&id,&call,generation,&receipt_key,failure,true) {
                        application.fail_ask_with_retry(&id,&source,&journal,&call,&format!("deliver failed after admission: {}",failure["reason"]),false,None);
                    }
                    application.finish_host_operation(&inflight_key);
                    return;
                }
                let rejected = matches!(
                    content["state"].as_str(),
                    Some("refused" | "failed" | "rejected" | "definitely_not_sent")
                );
                let turn_id = content["native_receipt"]["native_id"]
                    .as_str()
                    .filter(|id| !id.is_empty() && !id.starts_with("queued:"));
                if let Some(idle_key) = idle_key {
                    if rejected {
                        application.settle_idle_delivery(&id, &call.key, &idle_key, None);
                    } else if turn_id.is_some() {
                        application.settle_idle_delivery(&id, &call.key, &idle_key, turn_id);
                    } else if content["found"] == false {
                        application.settle_idle_delivery(&id, &call.key, &idle_key, None);
                    }
                } else if let Some(turn_id) = turn_id.filter(|_| !rejected && (!strict || super::ask_accepted::reconcile::admitted_receipt(&content))) {
                    let _ = application.jobs.update(&id, |job| {
                        if strict && (!poll_matches(job, &call.key, &expected_dispatch)
                            || !job.result.as_ref().is_some_and(|result|
                                result["generations"][&call.key].as_u64().unwrap_or_default() == generation
                                && result["dispatch"][&call.key]["delivery_key"] == receipt_key
                                && result["dispatch"][&call.key]["awaiting_receipt"] == true))
                        {
                            return;
                        }
                        if let Some(result) =
                            job.result.as_mut().filter(|result| result.is_object())
                        {
                            let dispatch = &mut result["dispatch"][&call.key];
                            dispatch["turn_id"] = json!(turn_id);
                            dispatch["awaiting_receipt"] = json!(false);
                            dispatch["ask_delivery_armed"] = Value::Null;
                            dispatch["last_activity_at"] = json!(unix_ms());
                        }
                    });
                } else if hand_out_deadline.is_some() {
                    proved_absent = hand_out_readback::receipt_proves_absence(
                        &content, &receipt_session, &receipt_key,
                    );
                } else if rejected && (!original_baseline || super::ask_accepted::reconcile::proves_no_send(&content)) {
                    rejected_original = true;
                    if expected_dispatch["ask_delivery_baseline"].is_object() {
                        // A generic refusal/failure is not proof that an uncertain
                        // effect never ran. Only the explicit pre-submission
                        // evidence can release this delivery for a retry.
                        let absent = super::ask_accepted::reconcile::proves_no_send(&content);
                        let mut expected = expected_dispatch.clone();
                        if absent {
                            let mut saved = false;
                            let _ = application.jobs.update(&id, |job| {
                                if poll_matches(job, &call.key, &expected_dispatch) {
                                    let dispatch = &mut job.result.as_mut().expect("pending poll has result")["dispatch"][&call.key];
                                    dispatch["awaiting_receipt"] = json!(false);
                                    dispatch["ask_delivery_armed"] = Value::Null;
                                    dispatch["refusal"] = json!({"code":"definitely_not_sent","effect":"none"});
                                    saved = true;
                                }
                            });
                            if saved {
                                expected["awaiting_receipt"] = json!(false);
                                expected["ask_delivery_armed"] = Value::Null;
                            } else {
                                application.finish_host_operation(&inflight_key);
                                return;
                            }
                        }
                        application.fail_ask_with_retry(&id, &source, &journal, &call,
                            if absent { "deliver failed: definitely not sent" } else { "delivery outcome unknown: rejection did not prove non-submission" },
                            absent, Some(&expected));
                    } else {
                        application.fail_ask(
                            &id, &source, &journal, &call,
                            &format!("deliver failed: {content}"),
                        );
                    }
                }
            }
            if let Some(deadline) = hand_out_deadline {
                application.recover_hand_out_delivery(&id, &source, &journal, &call,
                    &expected_dispatch, generation, &receipt_key, deadline, proved_absent,
                    observation_port.as_ref(), &identity).await;
                application.finish_host_operation(&inflight_key);
                return;
            }
            if !rejected_original && let Some(read_port) = observation_port {
                application.observe_uncertain_ask(&id, &call, &expected_dispatch, generation,
                    &receipt_key, &read_port, &identity).await;
            }
            if !rejected_original
                && deadline.is_some_and(|deadline| receipt_given_up(deadline, answered, unix_ms()))
                && application.ask_pending(&id, &call.key)
                && application
                    .jobs
                    .get(&id)
                    .ok()
                    .flatten()
                    .is_some_and(|job| {
                        (!expected_dispatch["ask_delivery_baseline"].is_object()
                            || poll_matches(&job, &call.key, &expected_dispatch))
                            && job.result.is_some_and(|result|
                                result["dispatch"][&call.key]["awaiting_receipt"] == true)
                    })
            {
                application.fail_ask_with_retry(
                    &id,
                    &source,
                    &journal,
                    &call,
                    "delivery outcome unknown: receipt deadline elapsed",
                    false,
                    expected_dispatch["ask_delivery_baseline"].is_object().then_some(&expected_dispatch),
                );
            }
            application.finish_host_operation(&inflight_key);
        });
    }

    pub(super) fn record_ask_read_error(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        expected: &Value,
        error: WorkflowReadError,
    ) {
        let mut exhausted = false;
        let mut active = false;
        let saved = self.jobs.update(id, |job| {
            if !poll_matches(job, &call.key, expected) {
                return;
            }
            if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                active = true;
                let dispatch = &mut result["dispatch"][&call.key];
                dispatch["read_error"] = json!({"code": error, "summary": error.summary()});
                if error.retryable() {
                    let now = unix_ms();
                    let started = dispatch["read_retry_started_at"].as_u64().unwrap_or(now);
                    dispatch["read_retry_started_at"] = json!(started);
                    let timeout = read_retry_window_ms(call.args["timeout_ms"].as_u64(), dispatch["remote"] == true);
                    let deadline = started.saturating_add(timeout);
                    exhausted = now >= deadline;
                    dispatch["read_retry_at"] = json!(now.saturating_add(1000).min(deadline));
                }
            }
        });
        if saved.is_ok() && active && (!error.retryable() || exhausted) {
            self.fail_ask_with_retry(
                id,
                source,
                journal,
                call,
                error.summary(),
                !exhausted,
                Some(expected),
            );
        }
    }

    pub(super) fn record_ask_activity(
        &self,
        id: &str,
        key: &str,
        dispatch: &Value,
        observed: &AskObservation,
    ) -> Value {
        let expected = dispatch.clone();
        let mut dispatch = expected.clone();
        let mut changed = false;
        if let Some(activity) = &observed.activity
            && dispatch["activity"] != *activity
        {
            changed = true;
            dispatch["activity"] = json!(activity);
            dispatch["terminal_turn"] = json!(observed.terminal_turn);
            dispatch["last_activity_at"] = json!(unix_ms());
            if let Some(text) = &observed.last_assistant {
                let end = text.floor_char_boundary(text.len().min(4096));
                dispatch["last_assistant"] = json!(&text[..end]);
            }
        }
        let worth = changed && activity_worth_saving(&expected, observed.terminal_turn, unix_ms());
        if worth || dispatch["read_retry_started_at"].is_number() {
            let _ = self.jobs.update(id, |job| {
                if poll_matches(job, key, &expected)
                    && let Some(result) = job.result.as_mut().filter(|result| result.is_object())
                {
                    let stored = &mut result["dispatch"][key];
                    if changed {
                        for field in [
                            "activity",
                            "last_activity_at",
                            "last_assistant",
                            "terminal_turn",
                        ] {
                            if let Some(value) = dispatch.get(field) {
                                stored[field] = value.clone();
                            }
                        }
                    }
                    stored["read_retry_started_at"] = Value::Null;
                    stored["read_retry_at"] = Value::Null;
                }
            });
        }
        dispatch
    }

    pub(super) fn poll_ask_timeout(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        dispatch: &Value,
        host: &Arc<WorkflowHost>,
    ) {
        let Some(error) = ask_timeout(call, dispatch) else {
            return;
        };
        if error.starts_with("wall clock") {
            self.stop_expired_ask(id, source, journal, call, dispatch, error);
            return;
        }
        if dispatch["idle_probe"] == true {
            self.fail_ask_with_retry(id, source, journal, call, &error, true, Some(dispatch));
            return;
        }
        let Some(session_ref) = dispatch["session_ref"].as_str() else {
            return;
        };
        let Some(turn_id) = dispatch["turn_id"].as_str() else {
            self.fail_ask_with_retry(
                id,
                source,
                journal,
                call,
                "idle probe requires the original turn",
                true,
                Some(dispatch),
            );
            return;
        };
        let port = if dispatch["remote"] == true {
            FLEET.get()
        } else {
            Some(&host.deliver)
        };
        let Some(port) = port.cloned() else {
            return;
        };
        let request_key = format!("{id}:{}:idle", call.key);
        let request = catalog::Request::Deliver(catalog::Deliver::Session {
            settings: None,
            session_ref: session_ref.to_owned(),
            message: "Report status and continue the same task.".into(),
            attachments: None,
            mode: catalog::DeliveryMode::Current,
            request_key: request_key.clone(),
            sender: None,
            expected_turn: Some(turn_id.to_owned()),
        });
        let receipt_guard = format!("receipt:{id}:{}", call.key);
        let mut inflight = self
            .inflight
            .lock()
            .expect("workflow dispatch state is not poisoned");
        if inflight.contains_key(&receipt_guard) {
            return;
        }
        let mut claimed = false;
        let saved = self.jobs.update(id, |job| {
            if poll_matches(job, &call.key, dispatch)
                && let Some(result) = job.result.as_mut().filter(|result| result.is_object())
            {
                let dispatch = &mut result["dispatch"][&call.key];
                if dispatch["idle_probe"] != true {
                    dispatch["idle_probe"] = json!(true);
                    dispatch["idle_delivery_key"] = json!(request_key);
                    dispatch["last_activity_at"] = json!(unix_ms());
                    claimed = true;
                }
            }
        });
        if saved.is_err() || !claimed {
            return;
        }
        inflight.insert(receipt_guard.clone(), id.to_owned());
        let application = self.clone_for_task();
        let identity = host.identity.clone();
        let (id, key) = (id.to_owned(), call.key.clone());
        tokio::spawn(async move {
            match port.call(&identity, request).await {
                None => application.settle_idle_delivery(&id, &key, &request_key, None),
                Some(result) if !delivery_requires_receipt(&result) => {
                    let turn = native_delivery_id(&result);
                    if turn.is_some() || result.is_error == Some(true) {
                        application.settle_idle_delivery(&id, &key, &request_key, turn);
                    }
                }
                _ => {}
            }
            application.finish_host_operation(&receipt_guard);
        });
    }

    pub(super) fn settle_idle_delivery(&self, id: &str, key: &str, delivery_key: &str, turn_id: Option<&str>) {
        let _ = self.jobs.update(id, |job| {
            if job.state == JobState::Waiting
                && let Some(result) = job.result.as_mut().filter(|result| result.is_object())
            {
                let dispatch = &mut result["dispatch"][key];
                if idle_delivery_pending(dispatch) {
                    dispatch["idle_delivery_key"] = Value::Null;
                    if turn_id.is_some_and(|turn_id| dispatch["turn_id"] == turn_id) {
                        dispatch["delivery_key"] = json!(delivery_key);
                        dispatch["terminal_turn"] = json!(false);
                        dispatch["last_activity_at"] = json!(unix_ms());
                    }
                }
            }
        });
    }
}
