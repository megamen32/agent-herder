use super::dispatch_decide::{self, Dispatch};
use super::*;
use workflows_core::journal::step_journal_value;

impl WorkflowApplication {
    async fn goal_list_for_cut(&self, run_id: &str, call: &PendingCall) -> Option<Value> {
        let topic = call.args["args"]["topic"].as_str()?;
        let id = call.args["args"]["id"].as_str()?;
        let read = PendingCall {
            key: format!("{}:goal_list_recovery", call.key),
            kind: "herder".into(),
            args: json!({"tool":"goal_list","args":{"topic":topic,"id":id}}),
            issued_rev: call.issued_rev,
        };
        self.execute_immediate(run_id, &read)
            .await
            .ok()
            .and_then(|value| value.get("item").cloned())
    }

    async fn capture_goal_set_before(&self, run_id: &str, pending: &mut [PendingCall]) {
        for call in pending.iter_mut().filter(|call| {
            call.kind == "herder"
                && call.args["tool"] == "goal_set"
                && call.args["args"]["id"].is_string()
                && !call.args["args"].get(cut_call::GOAL_SET_BEFORE).is_some()
        }) {
            if let Some(before) = self.goal_list_for_cut(run_id, call).await {
                call.args["args"][cut_call::GOAL_SET_BEFORE] = before;
            }
        }
    }

    async fn reconcile_goal_sets(
        &self,
        journal: &mut Journal,
        pending: &[PendingCall],
        _events: &[Value],
    ) {
        for call in pending.iter().filter(|call| {
            call.kind == "herder"
                && call.args["tool"] == "goal_set"
                && call.args["args"]["id"].is_string()
        }) {
            if !journal
                .get(&call.key)
                .is_some_and(unconfirmed_external_effect)
            {
                continue;
            }
            let Some(current) = self.goal_list_for_cut("goal-set-recovery", call).await else {
                continue;
            };
            let decision = cut_call::goal_set_after_cut(&call.args["args"], &current);
            journal.remove(&call.key);
            if decision == cut_call::GoalSetAfterCut::NewerChange {
                eprintln!("goal_set cut kept a newer change: {}", call.key);
            }
            stamp_journal(
                journal,
                call,
                JournalValue::Ok {
                    ok: true,
                    value: current,
                    rev: 0,
                    issued_rev: 0,
                },
            );
        }
    }

    pub(super) async fn advance_with_cursor(
        &self,
        id: String,
        source: String,
        mut journal: Journal,
        completion_cursor: Option<(String, String)>,
    ) {
        let stored = self.jobs.get(&id).ok().flatten();
        // Existing runs need the scheme that generated their journal keys.
        let key_scheme = key_scheme(stored.as_ref().and_then(|job| job.metadata.as_ref()));
        let stable_exec_order = stored
            .as_ref()
            .and_then(|job| job.metadata.as_ref())
            .is_some_and(|metadata| metadata["stable_exec_order"] == true);
        let mut events: Vec<Value> = stored
            .as_ref()
            .and_then(|job| job.metadata.as_ref())
            .and_then(|metadata| metadata.get("events"))
            .and_then(|value| value.as_array())
            .cloned()
            .unwrap_or_default();
        // An intent without an answer is a call that a stop of herder cut.
        if let Some(mut pending) = stored
            .as_ref()
            .and_then(|job| job.result.as_ref())
            .and_then(|result| {
                serde_json::from_value::<Vec<PendingCall>>(result["pending"].clone()).ok()
            })
        {
            self.capture_goal_set_before(&id, &mut pending).await;
            self.reconcile_goal_sets(&mut journal, &pending, &events)
                .await;
            cut_call::reopen(&mut journal, &pending, stable_exec_order);
        }
        let args = stored
            .as_ref()
            .and_then(|job| job.metadata.as_ref())
            .and_then(|metadata| metadata.get("args"))
            .cloned()
            .unwrap_or(Value::Null);
        let completion_cursor = completion_cursor
            .as_ref()
            .map(|(call_key, message_id)| (call_key.as_str(), message_id.as_str()));
        loop {
            if journal_has_unconfirmed_effect(&journal) {
                let (_, metadata) = self.snapshot(
                    &id,
                    &source,
                    &journal,
                    &events,
                    &args,
                    None,
                    completion_cursor,
                );
                if !self.record_outcome(
                    &id,
                    JobState::Failed,
                    Some(UNCONFIRMED_EXTERNAL_EFFECT.into()),
                    None,
                    metadata,
                    true,
                ) {
                    self.jobs.release_unconfirmed_claim(&id);
                }
                return;
            }
            let native_loader = self.exec_result_loader(&id);
            let step_source = source.clone();
            let step_journal = journal.clone();
            let step_args = args.clone();
            let metadata = self
                .jobs
                .get(&id)
                .ok()
                .flatten()
                .and_then(|job| job.metadata)
                .unwrap_or(Value::Null);
            let used = metadata["cpu_ms"].as_u64().unwrap_or(0);
            let limit = Arc::new(AtomicU64::new(
                metadata["cpu_limit_ms"].as_u64().unwrap_or(u64::MAX),
            ));
            let step_limit = Arc::clone(&limit);
            let abort = self
                .aborts
                .lock()
                .expect("workflow abort state is not poisoned")
                .entry(id.clone())
                .or_insert_with(|| Arc::new(AtomicBool::new(false)))
                .clone();
            if self.is_cancelling(&id) {
                abort.store(true, Ordering::Relaxed);
            }
            #[cfg(test)]
            let synchronous_test_gate = self.synchronous_test_gate.clone();
            let joined = tokio::task::spawn_blocking(move || {
                let started = Instant::now();
                let step = run_step_interruptible(
                    &step_source,
                    &step_journal,
                    &step_args,
                    key_scheme,
                    abort,
                    Some((used, step_limit)),
                    Some(native_loader),
                    #[cfg(test)]
                    synchronous_test_gate,
                );
                (
                    step,
                    started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
                )
            })
            .await;
            let Some((step, elapsed)) = dispatch_decide::ended_step(
                joined.map_err(|error| (error.is_cancelled(), error.to_string())),
            ) else {
                return;
            };
            let _ = self.jobs.update(&id, |job| {
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                metadata["cpu_ms"] = json!(used.saturating_add(elapsed));
                let limit = limit.load(Ordering::Relaxed);
                if limit != u64::MAX {
                    metadata["cpu_limit_ms"] = json!(limit);
                }
            });
            match step {
                StepResult::Completed(value) => {
                    let (_, metadata) = self.snapshot(
                        &id,
                        &source,
                        &journal,
                        &events,
                        &args,
                        None,
                        completion_cursor,
                    );
                    let result = if metadata["artifacts"]
                        .as_object()
                        .is_some_and(|artifacts| !artifacts.is_empty())
                    {
                        json!({"value":value,"artifacts":metadata["artifacts"]})
                    } else {
                        value
                    };
                    self.record(&id, JobState::Completed, None, Some(result), metadata);
                    return;
                }
                StepResult::Failed(error) => {
                    let (_, metadata) = self.snapshot(
                        &id,
                        &source,
                        &journal,
                        &events,
                        &args,
                        None,
                        completion_cursor,
                    );
                    self.record(&id, JobState::Failed, Some(error), None, metadata);
                    return;
                }
                StepResult::Suspended(mut pending) => {
                    self.capture_goal_set_before(&id, &mut pending).await;
                    if stored
                        .as_ref()
                        .and_then(|job| job.result.as_ref())
                        .is_some_and(|saved| {
                            resume_dispatch_guard::positional_call_requires_reconciliation(
                                saved, &pending,
                            )
                        })
                    {
                        let (_, metadata) = self.snapshot(
                            &id,
                            &source,
                            &journal,
                            &events,
                            &args,
                            None,
                            completion_cursor,
                        );
                        self.record(
                            &id,
                            JobState::Failed,
                            Some("workflow_resume_requires_reconciliation".into()),
                            None,
                            metadata,
                        );
                        return;
                    }
                    if let Some(kind) = pending
                        .iter()
                        .filter(|call| call.kind == "wait")
                        .filter_map(|call| call.args["kind"].as_str())
                        .find(|kind| *kind != "timer" && *kind != "mcpResource")
                    {
                        let (_, metadata) = self.snapshot(
                            &id,
                            &source,
                            &journal,
                            &events,
                            &args,
                            None,
                            completion_cursor,
                        );
                        self.record(
                            &id,
                            JobState::Failed,
                            Some(format!(
                                "wait kind '{kind}' is not available in a workflow sandbox; only {{kind:'timer', delayMs}} is. To wait on sessions, processes, files, URLs or webhooks, use the wait tool from a session"
                            )),
                            None,
                            metadata,
                        );
                        return;
                    }
                    let mut due_at = None;
                    let mut changed = false;
                    for call in &pending {
                        let before = journal.len();
                        match dispatch_decide::dispatch(&call.kind, &call.args) {
                            Dispatch::Decide => {
                                // Old saved recipes can still resume with a pending decision.
                                let entry = JournalValue::Err {
                                    ok: false,
                                    error: "unknown decision".into(),
                                    rev: 0,
                                    issued_rev: 0,
                                };
                                stamp_journal(&mut journal, call, entry);
                                changed = true;
                            }
                            Dispatch::Now => {
                                stamp_journal(
                                    &mut journal,
                                    call,
                                    JournalValue::Ok {
                                        ok: true,
                                        value: json!(unix_ms()),
                                        rev: 0,
                                        issued_rev: 0,
                                    },
                                );
                                changed = true;
                            }
                            Dispatch::Event => {
                                events.push(json!({
                                    "key": call.key,
                                    "kind": call.kind,
                                    "value": call.args.get("value").cloned().unwrap_or(Value::Null),
                                }));
                                stamp_journal(
                                    &mut journal,
                                    call,
                                    JournalValue::Ok {
                                        ok: true,
                                        value: Value::Null,
                                        rev: 0,
                                        issued_rev: 0,
                                    },
                                );
                                changed = true;
                            }
                            Dispatch::Step => {
                                stamp_journal(&mut journal, call, step_journal_value(&call.args));
                                changed = true;
                            }
                            Dispatch::Artifact => {
                                let outcome = self.store_artifact(&id, call);
                                let value = match outcome {
                                    Ok(_) => JournalValue::Ok {
                                        ok: true,
                                        value: Value::Null,
                                        rev: 0,
                                        issued_rev: 0,
                                    },
                                    Err(error) => JournalValue::Err {
                                        ok: false,
                                        error,
                                        rev: 0,
                                        issued_rev: 0,
                                    },
                                };
                                stamp_journal(&mut journal, call, value);
                                changed = true;
                            }
                            Dispatch::External => {
                                if self.is_cancelling(&id) {
                                    self.cancel(&id);
                                    return;
                                }
                                // The external effect can happen before a reply is
                                // durable. Commit an intent first; after an owner
                                // crash `cut_call` decides what an unconfirmed call may do.
                                stamp_journal(
                                    &mut journal,
                                    call,
                                    JournalValue::Err {
                                        ok: false,
                                        error: UNCONFIRMED_EXTERNAL_EFFECT.into(),
                                        rev: 0,
                                        issued_rev: 0,
                                    },
                                );
                                if stable_exec_order {
                                    sequence_journal(&mut journal);
                                }
                                let (intent, metadata) = self.snapshot(
                                    &id,
                                    &source,
                                    &journal,
                                    &events,
                                    &args,
                                    Some((&pending, due_at)),
                                    completion_cursor,
                                );
                                if !self.record(
                                    &id,
                                    JobState::Running,
                                    None,
                                    Some(intent),
                                    metadata,
                                ) {
                                    // Guest execution has not started: allow the
                                    // ordinary tick to recover the claim.
                                    self.jobs.release_unconfirmed_claim(&id);
                                    return;
                                }
                                let outcome = self.execute_immediate(&id, call).await;
                                let value = match outcome {
                                    Ok(value) => JournalValue::Ok {
                                        ok: true,
                                        value,
                                        rev: 0,
                                        issued_rev: 0,
                                    },
                                    Err(error) => JournalValue::Err {
                                        ok: false,
                                        error,
                                        rev: 0,
                                        issued_rev: 0,
                                    },
                                };
                                stamp_journal(&mut journal, call, value);
                                changed = true;
                            }
                            Dispatch::Immediate => {
                                if self.is_cancelling(&id) {
                                    self.cancel(&id);
                                    return;
                                }
                                let guarded = dispatch_decide::guarded(&call.kind);
                                let mut immediate_claim = None;
                                if guarded {
                                    let (mut result, metadata) = self.snapshot(
                                        &id,
                                        &source,
                                        &journal,
                                        &events,
                                        &args,
                                        Some((&pending, None)),
                                        completion_cursor,
                                    );
                                    result["dispatch"][&call.key]["immediate_intent"] = json!(true);
                                    #[cfg(test)]
                                    if let Some(before) = &self.immediate_test_before_dispatch {
                                        before(&id);
                                    }
                                    match self.claim_immediate_effect(&id, &call.key, &result).await
                                    {
                                        ImmediateStart::Claimed(claim) => {
                                            immediate_claim = Some(claim)
                                        }
                                        ImmediateStart::NotAdmitted => {
                                            if self.is_cancelling(&id) {
                                                self.cancel(&id);
                                            }
                                            return;
                                        }
                                        ImmediateStart::Reconcile => {
                                            while !self.record_outcome(
                                                &id,
                                                JobState::Failed,
                                                Some(UNCONFIRMED_EXTERNAL_EFFECT.into()),
                                                None,
                                                metadata.clone(),
                                                true,
                                            ) {
                                                if self.is_cancelling(&id) {
                                                    self.cancel(&id);
                                                    return;
                                                }
                                                if self.jobs.get(&id).is_ok_and(|job| {
                                                    job.is_some_and(|job| {
                                                        job.state != JobState::Running
                                                    })
                                                }) {
                                                    return;
                                                }
                                                tokio::time::sleep(Duration::from_millis(250))
                                                    .await;
                                            }
                                            if self.is_cancelling(&id) {
                                                self.cancel(&id);
                                            }
                                            return;
                                        }
                                    }
                                }
                                let outcome = self.execute_immediate(&id, call).await;
                                #[cfg(test)]
                                if matches!(call.kind.as_str(), "state.set" | "state.delete")
                                    && outcome.is_ok()
                                    && let Some(effect) = &self.immediate_test_effect
                                {
                                    effect();
                                }
                                let value = match outcome {
                                    Ok(value) => JournalValue::Ok {
                                        ok: true,
                                        value,
                                        rev: 0,
                                        issued_rev: 0,
                                    },
                                    Err(error) => JournalValue::Err {
                                        ok: false,
                                        error,
                                        rev: 0,
                                        issued_rev: 0,
                                    },
                                };
                                if guarded {
                                    let stored = self
                                        .persist_immediate_receipt(&id, call, &value, &events)
                                        .await;
                                    drop(immediate_claim);
                                    let Some(stored) = stored else {
                                        if self.is_cancelling(&id) {
                                            self.cancel(&id);
                                        }
                                        return;
                                    };
                                    journal = stored;
                                    if self.is_cancelling(&id) {
                                        self.cancel(&id);
                                        return;
                                    }
                                    if journal_has_unconfirmed_effect(&journal) {
                                        changed = true;
                                        break;
                                    }
                                } else {
                                    stamp_journal(&mut journal, call, value);
                                }
                                changed = true;
                            }
                            Dispatch::Timer => {
                                due_at = Some(dispatch_decide::timer_due(
                                    &call.kind,
                                    &call.args,
                                    unix_ms(),
                                ));
                            }
                            Dispatch::Ignore => {}
                        }
                        // Publish every external reply before running guest
                        // code again, even for an old unsequenced journal.
                        // Otherwise an unrelated CPU checkpoint can consume a
                        // failure while the external intent remains unresolved.
                        if dispatch_decide::checkpoint(
                            &call.kind,
                            stable_exec_order,
                            before,
                            journal.len(),
                        ) {
                            if stable_exec_order {
                                sequence_journal(&mut journal);
                            }
                            let (result, metadata) = self.snapshot(
                                &id,
                                &source,
                                &journal,
                                &events,
                                &args,
                                Some((&pending, due_at)),
                                completion_cursor,
                            );
                            // The reply is held in memory and MUST NOT be
                            // obtained by calling the external tool a second
                            // time. Keep retrying this identical checkpoint
                            // if persistence is temporarily unavailable.
                            let mut retries = 0;
                            while !self.record(
                                &id,
                                JobState::Running,
                                None,
                                Some(result.clone()),
                                metadata.clone(),
                            ) {
                                if self.is_cancelling(&id) {
                                    return;
                                }
                                if self.jobs.get(&id).is_ok_and(|job| {
                                    job.is_some_and(|job| job.state != JobState::Running)
                                }) {
                                    return;
                                }
                                retries += 1;
                                if dispatch_decide::retry_limit_reached(retries, 50) {
                                    // The pre-effect intent is durable. A later
                                    // tick may replay either this answer or an
                                    // unconfirmed receipt, never the external call.
                                    self.jobs.release_unconfirmed_claim(&id);
                                    return;
                                }
                                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                            }
                        }
                    }
                    if changed {
                        continue;
                    }
                    let (result, metadata) = self.snapshot(
                        &id,
                        &source,
                        &journal,
                        &events,
                        &args,
                        Some((&pending, due_at)),
                        completion_cursor,
                    );
                    if self.record(&id, JobState::Waiting, None, Some(result), metadata) {
                        self.prepare_exec_calls(&id, &source, &pending);
                    }
                    return;
                }
            }
        }
    }
}
