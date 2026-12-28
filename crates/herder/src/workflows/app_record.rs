use super::*;

#[tokio::test]
async fn suspended_snapshot_reads_the_registry_once() {
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&dir.path().join("owner.db")).unwrap();
    let job = app.jobs.start("workflow", "snapshot", None).unwrap();
    let before = app.jobs.loads.load(Relaxed);
    let _ = app.snapshot(&job.id, "", &Journal::new(), &[], &Value::Null, Some((&[], None)), None);
    assert_eq!(app.jobs.loads.load(Relaxed) - before, 1);
}

/// The rerun numbers of a run: a resume writes them to the result first, a finished run has them in the metadata only.
fn kept_generations(result: Option<&Value>, metadata: Option<&Value>) -> Option<Value> {
    [result, metadata]
        .into_iter()
        .flatten()
        .find_map(|saved| saved.get("generations").filter(|numbers| numbers.is_object()).cloned())
}

#[test]
fn rerun_numbers_come_from_the_result_and_then_from_the_metadata() {
    let (new, old) = (json!({"generations":{"ask":4}}), json!({"generations":{"ask":3}}));
    assert_eq!(kept_generations(Some(&new), Some(&old)), Some(json!({"ask":4})));
    assert_eq!(kept_generations(Some(&json!("the answer")), Some(&old)), Some(json!({"ask":3})));
    assert_eq!(kept_generations(Some(&json!({"generations":null})), Some(&json!({}))), None);
}

impl WorkflowApplication {
    /// What a resume needs (`result`) and what a reader needs (`metadata`) for a run.
    pub(super) fn snapshot(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        events: &[Value],
        args: &Value,
        suspended: Option<(&[PendingCall], Option<u64>)>,
        completion_cursor: Option<(&str, &str)>,
    ) -> (Value, Value) {
        let mut dispatch = self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .and_then(|job| job.result)
            .and_then(|result| result.get("dispatch").cloned())
            .unwrap_or_else(|| json!({}));
        // Artifact descriptors are engine metadata, never ordinary workflow output.
        let artifacts = self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .and_then(|job| job.metadata)
            .and_then(|metadata| metadata.get("artifacts").cloned())
            .unwrap_or_else(|| json!({}));
        if let Some((call_key, message_id)) = completion_cursor {
            dispatch[call_key]["last_message_id"] = json!(message_id);
        }
        // How often each ask was rerun: it is part of the delivery key, so a step must not lose it.
        let generations = self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .and_then(|job| kept_generations(job.result.as_ref(), job.metadata.as_ref()));
        let cpu_ms = self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .and_then(|job| job.metadata)
            .and_then(|metadata| metadata["cpu_ms"].as_u64())
            .unwrap_or(0);
        let mut metadata = json!({
            "source": source,
            "journal": journal,
            "dispatch": dispatch,
            "events": events,
            "args": args,
            "artifacts": artifacts,
        });
        if let Some(generations) = &generations {
            metadata["generations"] = generations.clone();
        }
        let stable_exec_order = self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .and_then(|job| job.metadata)
            .is_some_and(|metadata| metadata["stable_exec_order"] == true);
        let result = match suspended {
            Some((pending, due_at)) => {
                let previous_pending: BTreeMap<String, u64> = self
                    .jobs
                    .get(id)
                    .ok()
                    .flatten()
                    .and_then(|job| job.result)
                    .and_then(|result| {
                        serde_json::from_value::<Vec<PendingCall>>(result["pending"].clone()).ok()
                    })
                    .unwrap_or_default()
                    .into_iter()
                    .map(|call| (call.key, call.issued_rev))
                    .collect();
                let pending: Vec<PendingCall> = pending
                    .iter()
                    .cloned()
                    .map(|mut call| {
                        if let Some(issued_rev) = previous_pending.get(&call.key) {
                            call.issued_rev = *issued_rev;
                        }
                        call
                    })
                    .collect();
                let previous = self.jobs.get(id).ok().flatten().and_then(|job| job.result);
                let timers = timer_deadlines(&pending, previous.as_ref(), due_at, unix_ms());
                let due_at = timers.values().copied().min();
                let pending: Vec<PendingCall> = pending
                    .iter()
                    .map(|call| {
                        if call.kind != "exec" {
                            return call.clone();
                        }
                        let hash = previous
                            .as_ref()
                            .and_then(|result| result["pending"].as_array())
                            .and_then(|calls| {
                                calls.iter().find(|saved| {
                                    saved["key"] == call.key && saved["kind"] == "exec"
                                })
                            })
                            .and_then(|saved| saved["args"]["optionsHash"].as_str())
                            .map(str::to_owned)
                            .unwrap_or_else(|| native_exec::options_hash(&call.args));
                        PendingCall {
                            key: call.key.clone(),
                            kind: call.kind.clone(),
                            args: json!({"optionsHash":hash}),
                            issued_rev: call.issued_rev,
                        }
                    })
                    .collect();
                if pending.iter().any(|call| call.kind == "exec") {
                    metadata["native_exec_protocol"] = json!(1);
                }
                metadata["pending"] = json!(pending);
                metadata["due_at"] = json!(due_at);
                metadata["armed_waits"] = json!(pending.iter().filter(|call| call.kind == "wait" && call.args["kind"] == "mcpResource").map(|call| json!({
                    "position": call.key, "mode": "push", "status": "subscribing", "deadline_ms": call.args["deadlineMs"],
                })).collect::<Vec<_>>());
                let mut result = json!({
                    "source": source,
                    "journal": journal,
                    "pending": pending,
                    "due_at": due_at,
                    "timer_deadlines": timers,
                    "dispatch": dispatch,
                    "cpu_ms": cpu_ms,
                    "stable_exec_order": stable_exec_order,
                    "artifacts": artifacts,
                });
                if let Some(generations) = generations {
                    result["generations"] = generations;
                }
                result
            }
            None => Value::Null,
        };
        (result, metadata)
    }

    /// Write the outcome of one advancing step; a pending cancellation wins over progress.
    pub(super) fn record(
        &self,
        id: &str,
        state: JobState,
        error: Option<String>,
        result: Option<Value>,
        metadata: Value,
    ) -> bool {
        self.record_outcome(id, state, error, result, metadata, false)
    }

    // Only the host's durable journal barrier may request AI draining.
    pub(super) fn record_outcome(
        &self,
        id: &str,
        state: JobState,
        error: Option<String>,
        result: Option<Value>,
        mut metadata: Value,
        drain_ai: bool,
    ) -> bool {
        #[cfg(test)]
        if state == JobState::Failed && self.immediate_test_write.as_ref().is_some_and(|write| !write()) {
            return false;
        }
        let advancing = state == JobState::Running;
        let mut recorded = false;
        let mut finalizing = false;
        let mut chat_goes_on = false;
        let persisted = self.jobs.update(id, |job| {
            if matches!(job.state, JobState::Cancelling | JobState::Cancelled) {
                return;
            }
            metadata["events"] = json!(event_merge::merge_events(job.metadata.as_ref().and_then(|old| old["events"].as_array()).map_or(&[], Vec::as_slice), metadata["events"].as_array().map_or(&[], Vec::as_slice)));
            let immediate_intents = immediate_effect_intents(job);
            if !immediate_intents.is_empty() {
                metadata["immediate_effect_intents"] = json!(immediate_intents);
                immediate_receipts::retain_receipts(&mut metadata, job.metadata.as_ref().unwrap_or(&Value::Null), &immediate_intents);
            }
            for key in [
                "github",
                "named_generations",
                "worktree_identity",
                "repair_worker",
                "stable_ask_keys",
                "encoded_step_names",
                "non_retryable_admissions",
                "stable_exec_order",
                "owner_instance_id",
                "owner_principal",
                "native_exec_policy",
                "native_exec_protocol",
                "workflow",
                "definition_revision",
                "definition_lifetime",
                "cron_automation_revision",
                "requested_cpu_limit_ms",
                "workflow_name",
                "cpu_limit_ms",
                "cpu_ms",
                "external_reconciled",
                "leader",
                "question_seq",
            ] {
                if let Some(value) = job.metadata.as_ref().and_then(|old| old.get(key)) {
                    metadata[key] = value.clone();
                }
            }
            if drain_ai {
                // Retain the exact pre-effect call identity before cancellation
                // clears pending calls. This evidence is host-authored.
                metadata["external_reconciliation"] = external_reconciliation_bindings(
                    id, &metadata["journal"], job.result.as_ref()
                );
            }
            if matches!(state, JobState::Completed | JobState::Failed)
                && (native_exec::has_exec_work(job) || drain_ai)
            {
                metadata["native_finalization"] = json!(native_exec::NativeFinalization {
                    state,
                    error,
                    result,
                    drain_ai,
                });
                job.metadata = Some(metadata);
                job.state = JobState::Cancelling;
                job.status_message = Some(if drain_ai {
                    "workflow requires reconciliation; stopping remaining children".into()
                } else {
                    "workflow finishing; stopping remaining native processes".into()
                });
                finalizing = true;
                recorded = true;
                return;
            }
            job.status_message = Some(
                match state {
                    JobState::Completed => "workflow completed",
                    JobState::Failed => "workflow failed",
                    JobState::Running => "workflow running",
                    _ => "workflow suspended",
                }
                .into(),
            );
            if state == JobState::Completed {
                job.progress = 100;
                job.error = None;
            }
            let failed = state == JobState::Failed;
            let terminal = state.terminal();
            chat_goes_on = !job.state.terminal() && autopilot::followup::lets_a_chat_go_on(&job.request_key, &state);
            job.state = state;
            if let Some(error) = error {
                job.error = Some(error);
            }
            if failed {
                let mut terminal_result = job.result.clone().unwrap_or_else(|| json!({}));
                if result.is_none() {
                    resume_dispatch_guard::retain_failed_call_hashes(&mut terminal_result, &mut metadata);
                }
                terminal_result["pending"] = json!([]);
                job.result = Some(terminal_result);
            }
            if let Some(result) = result {
                let mut result = result;
                if !terminal
                    && let Some(dispatch) =
                        job.result.as_ref().and_then(|value| value.get("dispatch"))
                    && result.get("dispatch").is_some()
                {
                    let incoming = result["dispatch"].clone();
                    result["dispatch"] = dispatch.clone();
                    if let Some(calls) = incoming.as_object() {
                        for (key, call) in calls {
                            if !call["last_message_id"].is_null() {
                                result["dispatch"][key]["last_message_id"] =
                                    call["last_message_id"].clone();
                            }
                        }
                    }
                    metadata["dispatch"] = result["dispatch"].clone();
                }
                job.result = Some(result);
            }
            job.metadata = Some(metadata);
            recorded = true;
        });
        if !advancing {
            self.aborts
                .lock()
                .expect("workflow abort state is not poisoned")
                .remove(id);
        }
        if persisted.is_ok() && finalizing {
            self.cancel(id);
        }
        if persisted.is_ok() && chat_goes_on {
            self.sweep_after_ask(id);
        }
        persisted.is_ok() && recorded
    }

    #[cfg(test)]
    pub(super) async fn advance(&self, id: String, source: String, journal: Journal) {
        self.advance_with_cursor(id, source, journal, None).await;
    }
}
