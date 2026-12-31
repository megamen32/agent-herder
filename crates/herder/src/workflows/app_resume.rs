use super::*;

impl WorkflowApplication {
    #[cfg(test)]
    pub(super) async fn resume_run(
        &self,
        id: &str,
        source_mode: catalog::WorkflowResumeSource,
        rerun: &[String],
    ) -> Result<JobRecord, &'static str> {
        self.resume_run_with_resolution(id, source_mode, rerun, None, None).await
    }

    pub(super) async fn resume_run_with_resolution(
        &self,
        id: &str,
        source_mode: catalog::WorkflowResumeSource,
        rerun: &[String],
        resolution: Option<&catalog::WorkflowExternalResolution>,
        principal: Option<&str>,
    ) -> Result<JobRecord, &'static str> {
        let job = self
            .jobs
            .get(id)
            .map_err(|_| "workflow_store_unavailable")?
            .ok_or("workflow_run_not_found")?;
        self.resume_observed_job(id, job, source_mode, rerun, resolution, principal)
            .await
    }

    async fn resume_observed_job(
        &self,
        id: &str,
        job: JobRecord,
        source_mode: catalog::WorkflowResumeSource,
        rerun: &[String],
        resolution: Option<&catalog::WorkflowExternalResolution>,
        principal: Option<&str>,
    ) -> Result<JobRecord, &'static str> {
        if !(matches!(job.state, JobState::Failed | JobState::Cancelled)
            || job.state == JobState::Completed && !rerun.is_empty())
        {
            return Err("workflow_run_not_resumable");
        }
        // A resume allocates new delivery generations. A terminal admitted
        // failure explicitly forbids resubmission; a new request must be
        // independently authorized instead of reopening this run.
        if super::ask_accepted::resume_has_nonretryable_admission(&job) {
            return Err("workflow_resume_non_retryable_admission");
        }
        let snapshot = job.metadata.as_ref().ok_or("workflow_snapshot_missing")?;
        let old: Journal = serde_json::from_value(snapshot["journal"].clone())
            .map_err(|_| "workflow_snapshot_invalid")?;
        let mut reconciled = old.clone();
        if let Some(resolution) = resolution {
            if job.state != JobState::Failed
                || source_mode != catalog::WorkflowResumeSource::Same
                || !rerun.is_empty()
                || principal.is_none()
                || job.error.as_deref() != Some(UNCONFIRMED_EXTERNAL_EFFECT)
            {
                return Err("workflow_reconciliation_mismatch");
            }
            confirm_external_result(&mut reconciled, &snapshot["external_reconciliation"], resolution)?;
        }
        if unresolved_immediate_effect(&job, &reconciled) {
            return Err("workflow_resume_requires_reconciliation");
        }
        let (source, source_changed) = match source_mode {
            catalog::WorkflowResumeSource::Same => (
                snapshot["source"]
                    .as_str()
                    .ok_or("workflow_snapshot_invalid")?
                    .to_owned(),
                false,
            ),
            catalog::WorkflowResumeSource::Latest => {
                let name = job
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata["workflow_name"].as_str())
                    .ok_or("workflow_snapshot_invalid")?;
                let definition = self
                    .workflows
                    .get(name)
                    .map_err(|_| "workflow_store_unavailable")?
                    .ok_or("workflow_not_found")?;
                let blocks = self
                    .blocks
                    .list()
                    .map_err(|_| "workflow_store_unavailable")?;
                let source = compile_workflow(&compose_source(&blocks, &definition.source))
                    .map_err(|_| "workflow_compile_failed")?;
                let previous = snapshot["source"].as_str().ok_or("workflow_snapshot_invalid")?;
                let source_changed = source != previous;
                (source, source_changed)
            }
        };
        let kept = native_resume_journal(
            &reconciled,
            native_exec::has_exec_work(&job) || resolution.is_some()
                || snapshot["external_reconciled"] == true,
            source_changed, rerun,
        )?;
        // A confirmed process receipt with missing result files is not a
        // replayable completion. Refuse resume before reopening this run.
        self.validate_resume_outputs(&job)?;
        let dropped: Vec<String> = old
            .keys()
            .filter(|key| !kept.contains_key(*key))
            .cloned()
            .collect();
        let positional_marks = resume_dispatch_guard::positional_resume_marks(
            source_changed, snapshot, job.result.as_ref(), &dropped,
        );
        if resume_dispatch_guard::dispatch_requires_reconciliation(
            snapshot, job.result.as_ref(), |key, receipt| {
                kept.get(key).is_some_and(|value| value.is_ok() && value.native_receipt().is_none()
                    && serde_json::from_value::<JournalValue>(receipt.clone()).is_ok_and(|saved| &saved == value))
            },
        ) {
            return Err("workflow_resume_requires_reconciliation");
        }
        if self.host.is_none()
            && dropped
                .iter()
                .any(|key| snapshot["dispatch"][key]["session_ref"].is_string())
        {
            return Err("workflow_resume_child_unreachable");
        }
        if let Some(host) = &self.host {
            for key in &dropped {
                let dispatch = &snapshot["dispatch"][key];
                let Some(session_ref) = dispatch["session_ref"].as_str() else {
                    continue;
                };
                let port = if dispatch["remote"] == true {
                    FLEET.get().cloned()
                } else {
                    Some(host.reads.get().unwrap_or(&host.deliver).clone())
                };
                if let Some(port) = port {
                    let stopped = port
                        .call(
                            &host.identity,
                            catalog::Request::Stop(catalog::Stop::Stop {
                                session_ref: session_ref.to_owned(),
                                request_key: format!("wf-resume:{id}:{key}"),
                                expected_delivery_key: None,
                            }),
                        )
                        .await;
                    let confirmed = stopped.as_ref().is_some_and(|result| {
                        if result.is_error == Some(true) {
                            return false;
                        }
                        result.structured_content.as_ref().is_some_and(|content| {
                            content["outcome"] == "confirmed"
                                || content["native_interrupt"] == "acknowledged"
                                || content["terminal"] == true
                        })
                    });
                    if !confirmed && dispatch["terminal_turn"] != true {
                        return Err("workflow_resume_stop_unconfirmed");
                    }
                }
            }
        }
        let from_state = job.state.clone();
        let kept_count = kept.len();
        let dropped_count = dropped.len();
        let mut changed = false;
        let reopened = self
            .jobs
            .reopen(id, |current| {
                if current != &job {
                    return;
                }
                let job = current;
                changed = true;
                let mut next = job.metadata.clone().unwrap_or_else(|| json!({}));
                let receipts = serde_json::from_value::<Journal>(next["immediate_confirmed_receipts"].clone()).unwrap_or_default();
                next["immediate_confirmed_receipts"] = json!(immediate_receipts::merge_confirmed(&immediate_effect_intents(job), &receipts, &reconciled));
                next["source"] = json!(source);
                next["journal"] = json!(kept);
                next["pending"] = json!([]);
                next["resume_intent"] = json!(true);
                for key in &dropped {
                    if snapshot["dispatch"][key].is_object() {
                        let generation = next["generations"][key].as_u64().unwrap_or(0) + 1;
                        next["generations"][key] = json!(generation);
                        let named = next["named_generations"][key].as_u64().unwrap_or(0) + 1;
                        next["named_generations"][key] = json!(generation.max(named));
                    }
                }
                if let Some(dispatch) = next["dispatch"].as_object_mut() {
                    dispatch.retain(|key, _| !dropped.contains(key));
                }
                resume_dispatch_guard::apply_positional_resume_marks(&mut next, &positional_marks);
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                resume_dispatch_guard::apply_positional_resume_marks(metadata, &positional_marks);
                // Kept in the metadata alone: every snapshot of the run writes its result anew.
                if let Some(named) = next.as_object_mut().and_then(|next| next.remove("named_generations")) {
                    metadata["named_generations"] = named;
                }
                if let Some(resolution) = resolution {
                    metadata["external_reconciled"] = json!(true);
                    metadata["external_reconciliation"] = json!([]);
                    if !metadata["events"].is_array() { metadata["events"] = json!([]); }
                    metadata["events"].as_array_mut().expect("events is an array").push(json!({
                        "kind": "external_reconciliation",
                        "key": resolution.key, "revision": resolution.revision,
                        "call_hash": resolution.call_hash, "principal": principal,
                        "evidence": resolution.evidence,
                        "value_hash": native_exec::options_hash(&resolution.value),
                    }));
                    next["external_reconciled"] = json!(true);
                    next["external_reconciliation"] = json!([]);
                    next["events"] = metadata["events"].clone();
                }
                metadata["immediate_confirmed_receipts"] = next["immediate_confirmed_receipts"].clone();
                if let Some(object) = metadata.as_object_mut() {
                    object.remove("journal");
                }
                job.result = Some(next);
                job.state = JobState::Waiting;
                job.error = None;
                job.status_message = Some("workflow resumed".into());
                if !metadata["events"].is_array() {
                    metadata["events"] = json!([]);
                }
                metadata["events"]
                    .as_array_mut()
                    .expect("events is an array")
                    .push(json!({"kind":"resume", "from_state":from_state, "kept":kept_count, "dropped":dropped_count}));
            })
            .map_err(|_| "workflow_store_unavailable")?
            .ok_or("workflow_run_not_found")?;
        if !changed || reopened.state != JobState::Waiting
            || reopened
                .result
                .as_ref()
                .is_none_or(|result| result["resume_intent"] != true)
        {
            return Err("workflow_run_changed");
        }
        // The accepted plan is the committed reopen snapshot, not later
        // scheduler progress. Keep the existing wake without rereading it.
        self.tick();
        Ok(reopened)
    }

    pub(super) fn tick_finding(&self, job: &JobRecord, jobs: &[Arc<JobRecord>]) {
        let metadata = job.metadata.as_ref().unwrap_or(&Value::Null);
        if job.state == JobState::Cancelling {
            // An authorized publication in flight must settle before releasing its scope.
            if !publication_pending(job) {
                self.cancel(&job.id);
            }
            return;
        }
        if job.state != JobState::Queued {
            return;
        }
        let earlier_stop = |peer: &JobRecord| {
            peer.state == JobState::Cancelled
                && peer.updated_at_ms >= job.created_at_ms
                && !unstarted_finding(peer)
                && same_repair_scope(peer, metadata)
        };
        if jobs.iter().any(|peer| earlier_stop(peer)) {
            self.cancel(&job.id);
            return;
        }
        if !metadata["isolated_policy"].is_string() {
            self.finish_finding(
                &job.id,
                Err("legacy signed CodeRabbit job cannot be replayed".into()),
            );
            return;
        }
        #[cfg(target_os = "linux")]
        if let Some(repair) = &self.isolated_repair {
            let claimed = self.jobs.claim_queued(
                &job.id,
                |peer| earlier_stop(peer) || repair_conflicts(peer, metadata, true),
                |job| {
                    if let Some(metadata) = job.metadata.as_mut() {
                        metadata["native_repair_started"] = json!(true);
                    }
                    job.status_message = Some("isolated repair running".into());
                },
            );
            if matches!(claimed, Ok(true)) {
                let app = self.clone_for_task();
                let repair = Arc::clone(repair);
                let id = job.id.clone();
                let metadata = metadata.clone();
                tokio::spawn(async move {
                    let result = repair
                        .execute(&app.jobs, &id, &metadata)
                        .await
                        .map_err(|error| error.to_string());
                    app.finish_finding(&id, result);
                });
            }
        }
    }

    pub(super) fn finish_finding(&self, id: &str, result: Result<Value, String>) {
        if self
            .jobs
            .update(id, |job| Self::apply_finding_result(job, &result))
            .is_ok()
        {
            return;
        }
        let jobs = Arc::clone(&self.jobs);
        let id = id.to_owned();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if jobs
                    .update(&id, |job| Self::apply_finding_result(job, &result))
                    .is_ok()
                {
                    return;
                }
            }
        });
    }

    pub(super) fn apply_finding_result(job: &mut JobRecord, result: &Result<Value, String>) {
        let stopped = job.state == JobState::Cancelling;
        let published = result
            .as_ref()
            .is_ok_and(|value| value["published"].is_object());
        if published && let Some(metadata) = job.metadata.as_mut().and_then(Value::as_object_mut) {
            metadata.remove("publication_pending");
        }
        let uncertain = publication_pending(job);
        job.state = match (&result, stopped) {
            (_, true) => JobState::Cancelled,
            (Ok(_), false) => JobState::Completed,
            (Err(_), false) => JobState::Failed,
        };
        job.status_message = Some(
            if uncertain {
                "publication requires reconciliation"
            } else if stopped {
                "workflow cancelled"
            } else {
                "isolated repair finished"
            }
            .into(),
        );
        match result {
            Ok(value) if !stopped || published => job.result = Some(value.clone()),
            Err(error) => job.error = Some(error.clone()),
            _ => {}
        }
    }
}

#[cfg(test)]
mod acceptance_tests {
    use super::*;

    #[tokio::test]
    async fn stale_reopen_does_not_receive_the_winners_acceptance() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let job = application.jobs.start("workflow", "resume-acceptance-race", None).unwrap();
        let observed = application.jobs.update(&job.id, |job| {
            job.state = JobState::Failed;
            job.metadata = Some(json!({
                "source": "async function main() { return 7; }",
                "journal": Journal::new(), "dispatch": {}, "events": [],
            }));
        }).unwrap().unwrap();

        // Both readers observed the same failed record before either reopen.
        // Drive the real post-read compare-and-reopen boundary deterministically;
        // the first admission and subsequent scheduler claim are unchanged.
        let winner = application.resume_observed_job(
            &job.id, observed.clone(), catalog::WorkflowResumeSource::Same, &[], None, None,
        ).await;
        assert!(winner.is_ok());
        let before = application.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(before.state, JobState::Running);
        let loser = application.resume_observed_job(
            &job.id, observed, catalog::WorkflowResumeSource::Same, &[], None, None,
        ).await;
        assert_eq!(loser, Err("workflow_run_changed"));
        let after = application.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(after.state, before.state);
        assert_eq!(after.result, before.result);
        assert_eq!(after.metadata, before.metadata);
    }
}
