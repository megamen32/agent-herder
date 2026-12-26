use super::*;

impl WorkflowApplication {
    pub(super) fn tick(&self) {
        self.tick_cron_automations();
        let jobs = match self.jobs.live() {
            Ok(jobs) => jobs,
            Err(_) => return,
        };
        let mut occupied = BTreeMap::<SlotKey, usize>::new();
        for dispatch in jobs
            .iter()
            .filter(|job| self.owns_job(job))
            .filter(|job| holds_model_slots(&job.state))
            .filter_map(|job| job.result.as_ref()?.get("dispatch")?.as_object())
            .flat_map(|dispatch| dispatch.values())
        {
            if let Ok(key) = serde_json::from_value::<SlotKey>(dispatch["slot"].clone()) {
                *occupied.entry(key).or_default() += 1;
            }
        }
        for job in jobs.iter().filter(|job| self.owns_job(job)) {
            let recovered;
            let job = if job.state == JobState::Running && !signed_finding(job) {
                match self.jobs.recover_unowned_running(&job.id) {
                    Ok(Some(record)) => { recovered = record; &recovered }
                    _ => continue,
                }
            } else {
                job
            };
            if signed_finding(job) && !job.state.terminal() {
                self.tick_finding(job, &jobs);
                continue;
            }
            if job.state == JobState::Cancelling {
                if cancel_pause::is_due(job.metadata.as_ref(), unix_ms()) {
                    self.cancel(&job.id);
                }
                continue;
            }
            if job.state == JobState::Queued {
                if let Some(source) = job.metadata.as_ref().and_then(|meta| meta["source"].as_str()) {
                    // spawn_advance durably claims the record before effects;
                    // concurrent ticks and repeated Run calls share that claim.
                    self.spawn_advance(job.id.clone(), source.to_owned(), Journal::new());
                } else {
                    let _ = self.jobs.update(&job.id, |job| {
                        if job.state == JobState::Queued {
                            job.state = JobState::Failed;
                            job.error = Some("workflow_snapshot_missing".into());
                        }
                    });
                }
                continue;
            }
            if !matches!(job.state, JobState::Waiting | JobState::Interrupted) {
                if job.state.terminal()
                    && let Some((worker, key)) = repair_worker(job)
                    && let Some(host) = &self.host
                    && host
                        .reader
                        .mutation_finished(worker, &format!("{}:{key}", job.id))
                {
                    self.confirm_repair_worker(&job.id, key);
                }
                continue;
            }
            // A signed effect is never resumed through a saved guest journal.
            if signed_finding(job) {
                continue;
            }
            if job.state == JobState::Interrupted && self.jobs.resume_interrupted(&job.id).is_err()
            {
                crate::application::log_queue::line(format!("[workflow {}] failed to resume interrupted job", job.id));
                continue;
            }
            let Some(result) = job.result.as_ref() else {
                if let Some(source) = job.metadata.as_ref().and_then(|metadata| metadata["source"].as_str()) {
                    self.spawn_advance(job.id.clone(), source.to_owned(), Journal::new());
                    continue;
                }
                let _ = self.jobs.update(&job.id, |job| {
                    if job.state == JobState::Waiting && job.result.is_none() {
                        job.state = JobState::Failed;
                        job.error = Some("workflow_snapshot_missing".into());
                        job.status_message = Some("workflow failed".into());
                    }
                });
                continue;
            };
            let Some(source) = result["source"].as_str() else {
                continue;
            };
            let journal: Journal = match serde_json::from_value(result["journal"].clone()) {
                Ok(journal) => journal,
                Err(_) => continue,
            };
            if result["resume_intent"] == true || journal_has_unconfirmed_effect(&journal) {
                self.spawn_advance(job.id.clone(), source.to_owned(), journal);
                continue;
            }
            let pending: Vec<PendingCall> =
                serde_json::from_value(result["pending"].clone()).unwrap_or_default();
            if pending.iter().any(|call| {
                matches!(call.kind.as_str(), "state.set" | "state.delete")
                    || (matches!(call.kind.as_str(), "http" | "browser")
                        && result["dispatch"][&call.key]["immediate_intent"] == true)
            }) {
                self.spawn_advance(job.id.clone(), source.to_owned(), journal);
                continue;
            }
            // A due timer is a settled sibling, even if an exec is waiting for
            // capacity. Commit it before the admission-only replay can occur.
            if result["due_at"].as_u64().is_some_and(|due| due <= unix_ms()) {
                let mut next = journal;
                let mut due_calls: Vec<_> = pending.iter().filter(|call| {
                    (call.kind == "sleep" || (call.kind == "wait" && call.args["kind"] == "timer"))
                        && result["timer_deadlines"][&call.key].as_u64().is_none_or(|due| due <= unix_ms())
                }).collect();
                // If multiple timers expire between ticks, settle the earliest
                // deadline first rather than arbitrarily picking source order.
                due_calls.sort_by_key(|call| result["timer_deadlines"][&call.key].as_u64().unwrap_or(u64::MAX));
                for call in due_calls {
                    stamp_journal(&mut next, call, JournalValue::Ok {
                        ok: true, value: Value::Null, rev: 0, issued_rev: 0,
                    });
                }
                self.spawn_advance(job.id.clone(), source.to_owned(), next);
                continue;
            }
            let retry_native_admission = match self.drive_exec_calls(&job.id, source, &pending) {
                native_exec::ExecTick::Answered => continue,
                native_exec::ExecTick::RetryAdmission => true,
                native_exec::ExecTick::Idle => false,
            };
            // An immediate completion may have been committed immediately before
            // a crash. Its continuation must resume from that saved settlement,
            // even when it did not involve an external wait or process.
            if pending.is_empty()
                || pending.iter().any(|call| journal.contains_key(&call.key))
            {
                self.spawn_advance(job.id.clone(), source.to_owned(), journal);
                continue;
            }
            if let Some(call) = pending.iter().find(|call| {
                call.kind == "wait"
                    && call.args["kind"] == "mcpResource"
                    && !journal.contains_key(&call.key)
                    && (self.resource_transport.is_none()
                        || call.args["deadlineMs"]
                            .as_u64()
                            .is_some_and(|deadline| deadline <= unix_ms()))
            }) {
                let error = if call.args["deadlineMs"]
                    .as_u64()
                    .is_some_and(|deadline| deadline <= unix_ms())
                {
                    "resource wait deadline exceeded"
                } else {
                    "resource waits are disabled"
                };
                let mut next = None;
                let saved = self.jobs.update(&job.id, |job| {
                    if job.state == JobState::Waiting
                        && let Some(result) = job.result.as_mut()
                        && let Ok(mut current) =
                            serde_json::from_value::<Journal>(result["journal"].clone())
                        && !current.contains_key(&call.key)
                    {
                        stamp_journal(
                            &mut current,
                            call,
                            JournalValue::Err {
                                ok: false,
                                error: error.into(),
                                rev: 0,
                                issued_rev: 0,
                            },
                        );
                        result["journal"] = json!(current);
                        next = Some(current);
                    }
                });
                if saved.is_ok()
                    && let Some(next) = next
                {
                    self.spawn_advance(job.id.clone(), source.to_owned(), next);
                }
                continue;
            }
            if pending.iter().any(|call| {
                call.kind == "wait"
                    && call.args["kind"] == "mcpResource"
                    && journal.contains_key(&call.key)
            }) {
                self.spawn_advance(job.id.clone(), source.to_owned(), journal);
                continue;
            }
            for call in pending
                .iter()
                .filter(|call| call.kind == "wait" && call.args["kind"] == "mcpResource")
            {
                self.arm_resource(&job.id, source, call);
            }
            for call in pending.iter().filter(|call| call.kind == "agent.ask") {
                let recorded = &result["dispatch"][&call.key];
                if recorded["non_retryable_admission"] == true && recorded["admission_issued_rev"] == call.issued_rev
                    && crate::error::admitted_turn_failure(&recorded["refusal"]) {
                    self.fail_ask_with_retry(&job.id,source,&journal,call,&format!("deliver failed after admission: {}",recorded["refusal"]["reason"]),false,Some(recorded));
                    continue;
                }
                if call.args["harness"].as_str().is_some_and(|id| crate::adapters::profiles::profile(id).tool_loop)
                    && (call.args["options"]["tools"].is_array()
                        || !call.args["options"]["finalSchema"].is_null())
                {
                    let Some(host) = self.host.as_ref() else {
                        continue;
                    };
                    let key = slot_key(call, host);
                    let slot = json!(key);
                    let held = result["dispatch"][&call.key]["slot"] == slot;
                    if !held {
                        let limit = self
                            .slots
                            .lock()
                            .expect("workflow slots are not poisoned")
                            .limits
                            .get(&key)
                            .copied()
                            .unwrap_or_else(ModelSlots::maximum);
                        let used = occupied.entry(key).or_default();
                        if *used >= limit || !self.record_dispatch_attempt(&job.id, call, slot) {
                            continue;
                        }
                        *used += 1;
                    }
                    self.drive_deepseek_once(&job.id, source, &journal, &pending, call);
                    continue;
                }
                let reserved_worker = repair_worker(job)
                    .filter(|(_, key)| *key == call.key)
                    .map(|(worker, _)| worker);
                let fresh;
                let mut dispatch = &result["dispatch"][&call.key];
                if let Some(error) = wall_timeout(call, dispatch) {
                    self.note_expiry(&job.id, &call.key, dispatch);
                    {
                        let inflight = self
                            .inflight
                            .lock()
                            .expect("workflow dispatch state is not poisoned");
                        if inflight.contains_key(&format!("poll:{}:{}", job.id, call.key))
                            && !abandoned(dispatch, unix_ms())
                        {
                            continue;
                        }
                        // The completed poll may have replaced T1 with a correction turn.
                        fresh = self
                            .jobs
                            .get(&job.id)
                            .ok()
                            .flatten()
                            .filter(|job| job.state == JobState::Waiting)
                            .and_then(|job| job.result);
                    }
                    let Some(current) = &fresh else { continue };
                    if !current["pending"]
                        .as_array()
                        .is_some_and(|pending| pending.iter().any(|entry| entry["key"] == call.key))
                    {
                        continue;
                    }
                    dispatch = &current["dispatch"][&call.key];
                    if dispatch["dispatched"] != true || dispatch["terminal_turn"] == true {
                        if !self
                            .inflight
                            .lock()
                            .expect("workflow dispatch state is not poisoned")
                            .contains_key(&format!("{}:{}", job.id, call.key))
                        {
                            self.fail_ask(&job.id, source, &journal, call, &error);
                        }
                        continue;
                    }
                    if abandoned(dispatch, unix_ms()) {
                        // A read that hung over the whole grace kept the stop away: send it once now.
                        if dispatch["awaiting_receipt"] != true && !dispatch["stop_retry_at"].is_u64() {
                            self.stop_expired_ask(&job.id, source, &journal, call, dispatch, error.clone());
                        }
                        let error = format!("{error}; outcome unknown, its turn gave no proof of stopping");
                        self.fail_ask_with_retry(&job.id, source, &journal, call, &error, false, Some(dispatch));
                        continue;
                    }
                    if dispatch["awaiting_receipt"] != true {
                        self.stop_expired_ask(&job.id, source, &journal, call, dispatch, error);
                    }
                }
                if dispatch["awaiting_receipt"] == true || idle_delivery_pending(dispatch) {
                    let generation = result["generations"][&call.key].as_u64().unwrap_or_default();
                    self.poll_delivery_receipt(&job.id, source, &journal, call, dispatch, generation);
                }
                if dispatch["awaiting_receipt"] == true
                    || dispatch["read_retry_at"]
                        .as_u64()
                        .is_some_and(|next| next > unix_ms())
                {
                    continue;
                } else if dispatch["dispatched"] == true && (dispatch["remote"] == true
                    || super::ask_accepted::reconcile::observation_present(dispatch)) {
                    self.poll_remote(&job.id, source, &journal, call, dispatch);
                } else if dispatch["dispatched"] == true || reserved_worker.is_some() {
                    if self
                        .inflight
                        .lock()
                        .expect("workflow dispatch state is not poisoned")
                        .contains_key(&format!("{}:{}", job.id, call.key))
                    {
                        continue;
                    }
                    let Some(native_session_id) =
                        reserved_worker.or_else(|| dispatch["native_session_id"].as_str())
                    else {
                        continue;
                    };
                    self.poll_local(&job.id, source, &journal, call, dispatch, native_session_id);
                } else if let Some(host) = &self.host {
                    let inflight_key = format!("{}:{}", job.id, call.key);
                    // The attempt being sent right now decides itself; the limit only stops the next one.
                    if self.inflight.lock().expect("workflow dispatch state is not poisoned").contains_key(&inflight_key) {
                        continue;
                    }
                    if dispatch["attempts"].as_u64().unwrap_or(0) >= 5 {
                        self.fail_ask_with_retry(
                            &job.id,
                            source,
                            &journal,
                            call,
                            "workflow dispatch attempt limit reached",
                            false,
                            None,
                        );
                        continue;
                    }
                    if dispatch["create_check_at"]
                        .as_u64()
                        .is_some_and(|next| next > unix_ms())
                        || dispatch["delivery_retry_at"]
                            .as_u64()
                            .is_some_and(|next| next > unix_ms())
                    {
                        continue;
                    }
                    let previous = call.args["continue_key"]
                        .as_str()
                        .map(|key| &result["dispatch"][key]);
                    if let Some(previous) = previous
                        && let Some(error) = wall_timeout(call, previous)
                    {
                        if let Some(key) = call.args["continue_key"].as_str() {
                            self.note_expiry(&job.id, key, previous);
                        }
                        if abandoned(previous, unix_ms()) {
                            let error = format!("{error}; outcome unknown, its turn gave no proof of stopping");
                            self.fail_ask_with_retry(&job.id, source, &journal, call, &error, false, None);
                        } else if previous["dispatched"] == true && previous["terminal_turn"] != true {
                            self.stop_expired_ask(&job.id, source, &journal, call, previous, error);
                        } else {
                            self.fail_ask(&job.id, source, &journal, call, &error);
                        }
                        continue;
                    }
                    if previous
                        .and_then(|dispatch| dispatch["next_at"].as_u64())
                        .is_some_and(|next| next > unix_ms())
                    {
                        continue;
                    }
                    let mut inflight = self
                        .inflight
                        .lock()
                        .expect("workflow dispatch state is not poisoned");
                    if !inflight.contains_key(&inflight_key) {
                        let key = slot_key(call, host);
                        let limit = self
                            .slots
                            .lock()
                            .expect("workflow slots are not poisoned")
                            .limits
                            .get(&key)
                            .copied()
                            .unwrap_or_else(ModelSlots::maximum);
                        let slot = json!(key);
                        let already_held = dispatch["slot"] == slot
                            || previous.is_some_and(|prev| prev["slot"] == slot);
                        let used = occupied.entry(key).or_default();
                        if !already_held && *used >= limit {
                            if dispatch["queued_for_slot"] != true {
                                let _ = self.jobs.update(&job.id, |job| {
                                    if let Some(result) =
                                        job.result.as_mut().filter(|value| value.is_object())
                                    {
                                        result["dispatch"][&call.key]["queued_for_slot"] =
                                            json!(true);
                                    }
                                });
                            }
                            continue;
                        }
                        if !self.record_dispatch_attempt(&job.id, call, slot) {
                            continue;
                        }
                        *used += usize::from(!already_held);
                        inflight.insert(inflight_key.clone(), job.id.clone());
                        let application = self.clone_for_task();
                        let source = source.to_owned();
                        let journal = journal.clone();
                        let call = call.clone();
                        let host = Arc::clone(host);
                        let job_id = job.id.clone();
                        tokio::spawn(async move {
                            application
                                .dispatch_agent(job_id, source, journal, call, host)
                                .await;
                            application.finish_host_operation(&inflight_key);
                        });
                    }
                }
            }
            for call in pending.iter().filter(|call| {
                call.kind == "agent.ask" && result["dispatch"][&call.key]["question"].is_object()
            }) {
                self.drive_question(&job.id, call, &result["dispatch"][&call.key]);
            }
            let due_at = result["due_at"].as_u64();
            if due_at.is_some_and(|due| due <= unix_ms()) {
                let mut next = journal;
                for call in pending.iter().filter(|call| {
                    call.kind == "sleep" || (call.kind == "wait" && call.args["kind"] == "timer")
                }) {
                    stamp_journal(
                        &mut next,
                        call,
                        JournalValue::Ok {
                            ok: true,
                            value: Value::Null,
                            rev: 0,
                            issued_rev: 0,
                        },
                    );
                }
                self.spawn_advance(job.id.clone(), source.to_owned(), next);
            }
            // Admission-only replay must not preempt another ready scheduler,
            // but neither may a queued model request starve an available
            // native slot. Both schedulers have now had their turn.
            if retry_native_admission {
                self.retry_exec_admission(&job.id);
            }
        }
    }

    pub(super) fn tick_cron_automations(&self) {
        self.tick_cron_automations_at(unix_ms());
    }

    pub(super) fn tick_cron_automations_at(&self, now: u64) {
        if self.host.is_none() { return; }
        let due = match self.workflows.claim_due_cron(now) {
            Ok(due) => due,
            Err(_) => return,
        };
        for occurrence in due {
            let _ = self.workflows.admit_cron(&occurrence, &self.jobs, |workflow| {
                self.admit_workflow_run(
                    workflow.name.clone(), workflow.source.clone(), occurrence.event(), None, None, Some(&occurrence),
                ).ok()
            });
        }
    }
}
