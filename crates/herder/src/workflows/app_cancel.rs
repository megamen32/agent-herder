use super::*;

impl WorkflowApplication {
    /// Finish a requested cancellation; a terminal run is left as it is.
    pub(super) fn cancel(&self, id: &str) {
        self.cancel_children(id, |_, _| true);
    }

    /// Asks only the children that are `due` to stop; the others stay open.
    pub(super) fn cancel_children(&self, id: &str, due: fn(&JobRecord, &str) -> bool) {
        self.abort(id);
        let Some(job) = self.jobs.get(id).ok().flatten() else {
            return;
        };
        // Native termination is independent of an outstanding AI create or
        // poll. Send its stop request before waiting for those host operations.
        if !self.cancel_exec_calls(&job) {
            return;
        }
        let job = {
            let inflight = self.inflight.lock().expect("workflow dispatch state is not poisoned");
            if inflight.keys().any(|key| key.starts_with(&format!("{id}:immediate:"))) {
                return;
            }
            let Some(job) = self.jobs.get(id).ok().flatten() else { return; };
            if job.state == JobState::Cancelling && immediate_requires_reconciliation(&job) {
                match self.jobs.update(id, |job| {
                    if job.state == JobState::Cancelling {
                        mark_immediate_reconciliation(job);
                    }
                }) {
                    Ok(Some(job)) => job,
                    _ => return,
                }
            } else {
                job
            }
        };
        if job
            .metadata
            .as_ref()
            .is_some_and(|metadata| metadata.get("native_finalization").is_some())
            && !finalization_drains_ai(&job)
        {
            let mut finalized = false;
            let saved = self.jobs.update(id, |job| {
                // A concurrent explicit STOP removes this intent. In that case
                // continue through the existing AI-session cancellation path.
                if job.state == JobState::Cancelling
                    && job
                        .metadata
                        .as_ref()
                        .is_some_and(|metadata| metadata.get("native_finalization").is_some())
                    && !finalization_drains_ai(job)
                    && !immediate_requires_reconciliation(job)
                {
                    native_exec::finish_cancellation(job);
                    finalized = true;
                }
            });
            if saved.is_err() || finalized {
                return;
            }
        }
        let inflight = self
            .inflight
            .lock()
            .expect("workflow dispatch state is not poisoned");
        if inflight
            .keys()
            .any(|key| key.starts_with(&format!("{id}:")))
        {
            return;
        }
        // A create may have settled while native termination was checked.
        // Snapshot its latest durable identity under the existing inflight gate.
        let Some(job) = self.jobs.get(id).ok().flatten() else {
            return;
        };
        let cancel_sessions = job
            .metadata
            .as_ref()
            .and_then(|metadata| metadata["events"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|event| {
                (event["kind"] == "cancel").then(|| {
                    Some((
                        event["key"].as_str()?.to_owned(),
                        event["session_ref"].as_str()?.to_owned(),
                    ))
                })?
            })
            .collect::<BTreeMap<_, _>>();
        let drain_ai = finalization_drains_ai(&job);
        let children: Vec<(String, Option<String>, bool, Option<catalog::Create>, Option<String>)> = job
            .result
            .as_ref()
            .and_then(|result| {
                result["pending"].as_array().map(|pending| {
                    pending
                        .iter()
                        .filter_map(|call| {
                            let key = call["key"].as_str()?;
                            // A settled successful ask is not an active child
                            // of an automatic reconciliation failure.
                            if drain_ai && call["kind"] == "agent.ask"
                                && result["journal"].get(key)
                                    .and_then(|value| serde_json::from_value::<JournalValue>(value.clone()).ok())
                                    .is_some_and(|answer| answer.is_ok())
                            {
                                return None;
                            }
                            let dispatch = &result["dispatch"][key];
                            let session = dispatch["session_ref"]
                                .as_str()
                                .map(str::to_owned)
                                .or_else(|| cancel_sessions.get(key).cloned());
                            let create =
                                serde_json::from_value(dispatch["create_request"].clone()).ok();
                            if session.is_none() && create.is_none() {
                                return None;
                            }
                            let expected_delivery_key = drain_ai.then(|| {
                                dispatch["idle_delivery_key"].as_str()
                                    .or_else(|| dispatch["delivery_key"].as_str())
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| {
                                        let generation = result["generations"][key].as_u64().unwrap_or(0);
                                        format!("{id}:{key}:g{generation}")
                                    })
                            });
                            Some((
                                key.to_owned(),
                                session,
                                dispatch["remote"] == json!(true),
                                create,
                                expected_delivery_key,
                            ))
                        })
                        .collect()
                })
            })
            .unwrap_or_default();
        if children.is_empty() {
            let _ = self.jobs.update(id, |job| {
                if job.state == JobState::Cancelling && immediate_requires_reconciliation(job) {
                    mark_immediate_reconciliation(job);
                }
                native_exec::finish_cancellation(job);
            });
            return;
        }
        drop(inflight);
        let open = children.len();
        let children: Vec<_> = children.into_iter().filter(|(key, ..)| due(&job, key)).collect();
        if children.is_empty() {
            return;
        }
        let every_child = children.len() == open;
        let claim = format!("cancel:{id}");
        {
            let mut inflight = self
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned");
            if inflight.contains_key(&claim) {
                return;
            }
            inflight.insert(claim.clone(), id.to_owned());
        }
        let application = self.clone_for_task();
        let id = id.to_owned();
        tokio::spawn(async move {
            let mut reconciled = every_child;
            for (key, mut session, remote, create, expected_delivery_key) in children {
                if session.is_none() {
                    let Some(request) = create else {
                        continue;
                    };
                    let port = if remote {
                        FLEET.get().cloned()
                    } else {
                        application
                            .host
                            .as_ref()
                            .map(|host| Arc::clone(&host.create))
                    };
                    let Some(port) = port else {
                        reconciled = false;
                        continue;
                    };
                    let Some(host) = application.host.as_ref() else {
                        reconciled = false;
                        continue;
                    };
                    let mut request = request;
                    if let catalog::Create::Named { recover_only, .. } = &mut request {
                        *recover_only = true;
                    }
                    let Some(result) = port
                        .call(&host.identity, catalog::Request::Create(request))
                        .await
                    else {
                        reconciled = false;
                        continue;
                    };
                    let mut content = result.structured_content.unwrap_or(Value::Null);
                    if session_ref_from_create_content(&content).is_none()
                        && let Some(task_id) = content["_herder_create_task"].as_str()
                        && !remote
                        && let Some(resolver) = &host.create_resolver
                        && let Some(resolved) = resolver.resolve_create(task_id).await
                    {
                        content = resolved.structured_content.unwrap_or(Value::Null);
                    }
                    if let Some((created, _)) = session_ref_from_create_content(&content) {
                        let mut recorded = false;
                        let persisted = application.jobs.update(&id, |job| {
                            if job.state == JobState::Cancelling
                                && let Some(result) = job.result.as_mut()
                            {
                                result["dispatch"][&key]["session_ref"] = json!(created);
                                recorded = true;
                            }
                        });
                        if !recorded || !matches!(persisted, Ok(Some(_))) {
                            reconciled = false;
                            continue;
                        }
                        session = Some(created);
                    } else if content["code"] == "create_not_sent" {
                        continue;
                    } else {
                        // This is a replay of an admitted create; its immediate error cannot
                        // prove that the original attempt had no effect.
                        reconciled = false;
                        continue;
                    }
                }
                let session = session.expect("reconciled create has a session");
                let mut started = false;
                // Confirmed, or asked for so often that nobody will confirm it.
                let mut settled = false;
                let persisted = application.jobs.update(&id, |job| {
                    if job.state != JobState::Cancelling { return; }
                    let metadata = job.metadata.get_or_insert_with(|| json!({}));
                    if !metadata["events"].is_array() { metadata["events"] = json!([]); }
                    let events = metadata["events"].as_array_mut().expect("events is an array");
                    if let Some(event) = events.iter_mut().find(|event| event["kind"] == "cancel" && event["key"] == key) {
                        if event["session_ref"] != session { return; }
                        if event["outcome"] == "confirmed" {
                            settled = true;
                            return;
                        }
                        if cancel_pause::given_up(event) {
                            // The run ends and its event keeps saying that this stop was never confirmed.
                            event["outcome"] = json!("unconfirmed");
                            settled = true;
                            return;
                        }
                        event["outcome"] = json!("started");
                        cancel_pause::count_try(event, unix_ms());
                    } else {
                        let mut event = json!({"kind":"cancel", "key":key, "session_ref":session, "outcome":"started"});
                        cancel_pause::count_try(&mut event, unix_ms());
                        events.push(event);
                    }
                    started = true;
                });
                // A failed load, missing job, rejected transition or failed
                // publication is not an acknowledgement from the child.
                if !matches!(persisted, Ok(Some(_))) || (!started && !settled) {
                    reconciled = false;
                    continue;
                }
                if settled {
                    continue;
                }
                let port = if remote {
                    FLEET.get().cloned()
                } else {
                    application
                        .host
                        .as_ref()
                        .map(|host| host.reads.get().unwrap_or(&host.deliver).clone())
                };
                let result = if let (Some(port), Some(host)) = (port, application.host.as_ref()) {
                    port.call(
                        &host.identity,
                        catalog::Request::Stop(catalog::Stop::Stop {
                            session_ref: session.clone(),
                            request_key: format!("wf-cancel:{id}:{key}"),
                            expected_delivery_key,
                        }),
                    )
                    .await
                } else {
                    None
                };
                let outcome = match result {
                    Some(result) if result.is_error != Some(true) => result
                        .structured_content
                        .as_ref()
                        .map(|content| {
                            if content["hold"] == "active"
                                && matches!(
                                    content["native_interrupt"].as_str(),
                                    Some(
                                        "acknowledged"
                                            | "not_sent"
                                            | "not_attempted_no_known_handoff"
                                    )
                                )
                            {
                                "confirmed"
                            } else {
                                content["outcome"].as_str().unwrap_or("accepted")
                            }
                        })
                        .unwrap_or("accepted")
                        .to_owned(),
                    Some(_) => "failed".to_owned(),
                    None => "unavailable".to_owned(),
                };
                if outcome != "confirmed" {
                    reconciled = false;
                }
                let mut recorded = false;
                let persisted = application.jobs.update(&id, |job| {
                    if job.state == JobState::Cancelling
                        && let Some(events) = job
                            .metadata
                            .as_mut()
                            .and_then(|metadata| metadata["events"].as_array_mut())
                        && let Some(event) = events.iter_mut().find(|event| {
                            event["kind"] == "cancel" && event["key"] == key
                                && event["session_ref"] == session
                        })
                    {
                        event["outcome"] = json!(outcome);
                        recorded = true;
                    }
                });
                if !recorded || !matches!(persisted, Ok(Some(_))) {
                    reconciled = false;
                }
            }
            let _ = application.jobs.update(&id, |job| {
                if reconciled {
                    if job.state == JobState::Cancelling && immediate_requires_reconciliation(job) {
                        mark_immediate_reconciliation(job);
                    }
                    native_exec::finish_cancellation(job);
                }
            });
            application
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned")
                .remove(&claim);
        });
    }

    pub(super) async fn claim_immediate_effect(&self, id: &str, key: &str, snapshot: &Value) -> ImmediateStart {
        let claim_key = format!("{id}:immediate:{key}");
        let replayable_state_write = snapshot["pending"].as_array().is_some_and(|pending| {
            pending.iter().any(|call| call["key"] == key && matches!(call["kind"].as_str(), Some("state.set" | "state.delete")))
        });
        // This claim belongs only to this invocation, before execute_immediate.
        // It is never reconstructed from a durable intent after process loss.
        let mut pre_dispatch_claim = None;
        loop {
            let decision = {
                let mut inflight = self.inflight.lock().expect("workflow dispatch state is not poisoned");
                let busy = inflight.contains_key(&claim_key) && pre_dispatch_claim.is_none();
                let mut decision = ImmediateAdmissionDecision::Stopped;
                let mut admitted = false;
                let saved = self.jobs.update(id, |job| {
                    let intent = job.result.as_ref().is_some_and(|result| {
                        result["dispatch"][key]["immediate_intent"] == true
                    });
                    decision = immediate_admission_decision(job.state == JobState::Running, busy,
                        intent && pre_dispatch_claim.is_none() && !replayable_state_write);
                    if decision == ImmediateAdmissionDecision::Dispatch {
                        #[cfg(test)]
                        if self.immediate_test_write.as_ref().is_some_and(|write| !write()) { return; }
                        let stable_exec_order = job.metadata.as_ref()
                            .is_some_and(|metadata| metadata["stable_exec_order"] == true);
                        let Some(result) = immediate_intent_snapshot(job.result.as_ref(), snapshot, key, stable_exec_order) else {
                            decision = ImmediateAdmissionDecision::Unconfirmed;
                            return;
                        };
                        job.result = Some(result);
                        let intents = immediate_effect_intents(job);
                        if !intents.is_empty() {
                            job.metadata.get_or_insert_with(|| json!({}))["immediate_effect_intents"] = json!(intents);
                        }
                        inflight.insert(claim_key.clone(), id.to_owned());
                        admitted = true;
                    }
                });
                if admitted && pre_dispatch_claim.is_none() {
                    pre_dispatch_claim = Some(ImmediateEffectClaim {
                        inflight: Arc::clone(&self.inflight), key: claim_key.clone(),
                    });
                }
                match saved {
                    Ok(_) if decision == ImmediateAdmissionDecision::Dispatch && !admitted => None,
                    Ok(_) => Some(decision),
                    Err(_) => None,
                }
            };
            match decision {
                Some(ImmediateAdmissionDecision::Dispatch) => return ImmediateStart::Claimed(
                    pre_dispatch_claim.take().expect("admitted intent has a local claim")
                ),
                Some(ImmediateAdmissionDecision::Unconfirmed) => return ImmediateStart::Reconcile,
                Some(ImmediateAdmissionDecision::Stopped | ImmediateAdmissionDecision::Busy) => return ImmediateStart::NotAdmitted,
                None => tokio::time::sleep(Duration::from_millis(250)).await,
            }
        }
    }

    pub(super) async fn persist_immediate_receipt(
        &self, id: &str, call: &PendingCall, answer: &JournalValue, events: &[Value],
    ) -> Option<Journal> {
        loop {
            #[cfg(test)]
            if self.immediate_test_write.as_ref().is_some_and(|write| !write()) {
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            let mut stored = None;
            let saved = self.jobs.update(id, |job| {
                if !matches!(job.state, JobState::Running | JobState::Cancelling) { return; }
                let stable_exec_order = job.metadata.as_ref()
                    .is_some_and(|metadata| metadata["stable_exec_order"] == true);
                let Some(result) = job.result.as_mut() else { return; };
                let Some(journal) = immediate_receipt_journal(result, call, answer, stable_exec_order) else { return; };
                result["journal"] = json!(journal);
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                metadata["journal"] = json!(journal);
                let receipts = serde_json::from_value::<Journal>(metadata["immediate_confirmed_receipts"].clone()).unwrap_or_default();
                let intents = serde_json::from_value::<BTreeMap<String, String>>(metadata["immediate_effect_intents"].clone()).unwrap_or_default();
                metadata["immediate_confirmed_receipts"] = json!(immediate_receipts::merge_confirmed(&intents, &receipts, &journal));
                metadata["events"] = json!(event_merge::merge_events(metadata["events"].as_array().map_or(&[], Vec::as_slice), events));
                stored = Some(journal);
            });
            match saved {
                Ok(_) => return stored,
                Err(_) => tokio::time::sleep(Duration::from_millis(250)).await,
            }
        }
    }

    pub(super) fn abort(&self, id: &str) {
        if let Some(flag) = self
            .aborts
            .lock()
            .expect("workflow abort state is not poisoned")
            .remove(id)
        {
            flag.store(true, Ordering::Relaxed);
        }
    }
}
