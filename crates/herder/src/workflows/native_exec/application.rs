use super::cut::{attempt_key, failed_finalization, wants_replacement};
use super::*;

impl super::super::WorkflowApplication {
    fn exec_stop_owner_for(&self, job: &super::super::JobRecord) -> Result<String, ExecError> {
        let executor = self
            .native_exec
            .as_ref()
            .ok_or_else(|| ExecError::new("exec_not_authorized", "native executor unavailable"))?;
        let metadata = job
            .metadata
            .as_ref()
            .ok_or_else(|| ExecError::new("exec_not_authorized", "execution owner unavailable"))?;
        let owner = metadata["owner_principal"]
            .as_str()
            .ok_or_else(|| ExecError::new("exec_not_authorized", "execution owner unavailable"))?;
        if job.state != super::super::JobState::Cancelling
            || metadata["owner_instance_id"].as_str() != Some(executor.instance_ref())
            || self.owner_instance() != Some(executor.instance_ref())
        {
            return Err(ExecError::new(
                "exec_not_authorized",
                "durable stop owner mismatch",
            ));
        }
        executor.verify_stop_owner(owner)?;
        Ok(owner.into())
    }

    pub(in crate::workflows) fn exec_owner_for(
        &self,
        job: &super::super::JobRecord,
    ) -> Result<String, ExecError> {
        let owner = job
            .metadata
            .as_ref()
            .and_then(|metadata| metadata["owner_principal"].as_str())
            .ok_or_else(|| {
                ExecError::new(
                    "exec_not_authorized",
                    "workflow has no durable owner identity",
                )
            })?;
        let executor = self.native_exec.as_ref().ok_or_else(|| {
            ExecError::new(
                "exec_not_authorized",
                "native execution is not enabled for this owner",
            )
        })?;
        if self.owner_instance() != Some(executor.instance_ref())
            || job
                .metadata
                .as_ref()
                .and_then(|metadata| metadata["native_exec_policy"].as_str())
                != Some(executor.policy_generation())
        {
            return Err(ExecError::new(
                "exec_not_authorized",
                "workflow owner or trusted policy generation changed",
            ));
        }
        executor.verify_principal(owner)?;
        Ok(owner.into())
    }

    pub(in crate::workflows) fn authorize_exec_job(
        &self,
        job: &super::super::JobRecord,
    ) -> Result<(), ExecError> {
        if job
            .metadata
            .as_ref()
            .is_some_and(|metadata| metadata["native_exec_policy"].is_string())
        {
            self.exec_owner_for(job)?;
        }
        Ok(())
    }

    pub(in crate::workflows) fn authorize_native_run(&self) -> Result<(), ExecError> {
        if let Some(executor) = &self.native_exec {
            executor.policy.authorize_identity(executor.identity())?;
        }
        Ok(())
    }

    pub(in crate::workflows) fn exec_result_loader(&self, id: &str) -> ReplayLoader {
        let executor = self.native_exec.clone();
        let metadata = self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .and_then(|job| job.metadata)
            .unwrap_or(Value::Null);
        let owner = metadata["owner_principal"].as_str().map(str::to_owned);
        let instance = metadata["owner_instance_id"].as_str().map(str::to_owned);
        let generation = metadata["native_exec_policy"].as_str().map(str::to_owned);
        let run_id = id.to_owned();
        Arc::new(move |saved: &ExecJournal| {
            let executor = executor.as_ref().ok_or_else(|| {
                ExecError::new(
                    "exec_not_authorized",
                    "native execution is not enabled for this owner",
                )
            })?;
            let owner = owner.as_deref().ok_or_else(|| {
                ExecError::new(
                    "exec_not_authorized",
                    "workflow has no durable owner identity",
                )
            })?;
            if instance.as_deref() != Some(executor.instance_ref())
                || generation.as_deref() != Some(executor.policy_generation())
            {
                return Err(ExecError::new(
                    "exec_not_authorized",
                    "workflow owner or trusted policy generation changed",
                ));
            }
            let descriptor = saved.prepared.as_ref().ok_or_else(|| {
                ExecError::new(
                    "exec_reconcile_required",
                    "missing native completion receipt reference",
                )
            })?;
            executor.verify_descriptor(owner, &run_id, descriptor)?;
            // Launch/configuration errors are immutable journal outcomes. A
            // cleanup cancellation receipt must not reinterpret a failed spawn.
            if let Some(error) = &saved.error {
                return Err(error.clone());
            }
            executor
                .result(owner, &run_id, descriptor)
                .map(|result| serde_json::to_value(result).expect("execution result serializes"))
        })
    }

    /// Called only after a sanitized pending snapshot is durable. Admission is
    /// serialized with workflow_cancel by the existing registry lock.
    pub(in crate::workflows) fn prepare_exec_calls(
        &self,
        id: &str,
        source: &str,
        calls: &[super::super::PendingCall],
    ) {
        let mut answered = false;
        for call in calls.iter().filter(|call| call.kind == "exec") {
            let hash = options_hash(&call.args);
            let _ = self.jobs.update(id, |job| {
                if job.state != super::super::JobState::Waiting {
                    return;
                }
                let authority = self.exec_owner_for(job);
                let Some(result) = job.result.as_mut() else {
                    return;
                };
                if !result["pending"].as_array().is_some_and(|pending| {
                    pending
                        .iter()
                        .any(|entry| entry["key"] == call.key && entry["kind"] == "exec")
                }) || result["journal"].get(&call.key).is_some()
                {
                    return;
                }
                let expected = result["pending"]
                    .as_array()
                    .and_then(|pending| pending.iter().find(|entry| entry["key"] == call.key))
                    .and_then(|entry| entry["args"]["optionsHash"].as_str());
                let requested_key = attempt_key(&call.key, &result["dispatch"][&call.key]);
                let repeating = requested_key.as_ref() != call.key.as_str();
                let prepared = if expected != Some(hash.as_str()) {
                    Err(ExecError::new(
                        "exec_idempotency_conflict",
                        "execution parameters changed before admission",
                    ))
                } else {
                    authority.and_then(|owner| {
                        self.native_exec
                            .as_ref()
                            .expect("authorized executor")
                            .prepare(&owner, id, &requested_key, &call.args)
                    })
                };
                match prepared {
                    Ok(prepared) => {
                        let dispatch = &mut result["dispatch"][&call.key];
                        dispatch["nativeExec"] = json!(prepared);
                        dispatch["kind"] = json!("exec");
                        dispatch["state"] = json!("prepared");
                    }
                    Err(error) if error.code == "exec_resource_exhausted" && !repeating => {
                        result["dispatch"][&call.key] =
                            json!({"kind":"exec","state":"queued","optionsHash":hash});
                    }
                    Err(error) => {
                        record_exec_answer(
                            result,
                            &call.key,
                            ExecJournal::failed(hash.clone(), error),
                        );
                        answered = true;
                    }
                }
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                metadata["native_exec_protocol"] = json!(1);
                metadata["dispatch"] = result["dispatch"].clone();
                if let Some(object) = metadata.as_object_mut() {
                    object.remove("journal");
                }
            });
        }
        if answered {
            self.resume_after_exec(id, source);
        }
    }

    fn resume_after_exec(&self, id: &str, source: &str) -> bool {
        let Some(job) = self.jobs.get(id).ok().flatten() else {
            return false;
        };
        if job.state != super::super::JobState::Waiting {
            return false;
        }
        let Some(result) = job.result else {
            return false;
        };
        let Ok(journal) = serde_json::from_value(result["journal"].clone()) else {
            return false;
        };
        self.spawn_advance(id.into(), source.into(), journal);
        true
    }

    /// Every outstanding position is visited before continuing the guest. The
    /// process workers run concurrently; this tick does not wait for them.
    pub(in crate::workflows) fn drive_exec_calls(
        &self,
        id: &str,
        source: &str,
        calls: &[super::super::PendingCall],
    ) -> ExecTick {
        let mut answered = false;
        let mut queued = false;
        for call in calls.iter().filter(|call| call.kind == "exec") {
            let _ = self.jobs.update_shared(id, |job| {
                if job.state != super::super::JobState::Waiting {
                    return;
                }
                let authority = self.exec_owner_for(job);
                let Some(result) = job.result.as_ref() else {
                    return;
                };
                if result["journal"].get(&call.key).is_some() {
                    answered = true;
                    return;
                }
                let Ok(descriptor) = serde_json::from_value::<PreparedExec>(
                    result["dispatch"][&call.key]["nativeExec"].clone(),
                ) else {
                    // Raw arguments are regenerated by deterministic replay;
                    // they are never retained in the waiting snapshot.
                    queued = true;
                    return;
                };
                let observed = authority.and_then(|owner| {
                    self.native_exec
                        .as_ref()
                        .expect("authorized executor")
                        .observe_or_start(&owner, id, &descriptor)
                });
                if let Ok(ExecProgress::Pending(status)) = &observed
                    && result["dispatch"][&call.key]["status"] == *status
                {
                    return;
                }
                let repeat = observed.as_ref().err().is_some_and(|error| {
                    wants_replacement(&call.args, &result["dispatch"][&call.key], error, &descriptor)
                        && self.native_exec.as_ref().is_some_and(|executor| executor.original_was_cut(&descriptor))
                });
                let job = std::sync::Arc::make_mut(job);
                let result = job.result.as_mut().expect("checked above");
                match observed {
                    Ok(ExecProgress::Pending(status)) => {
                        result["dispatch"][&call.key]["status"] = status
                    }
                    Ok(ExecProgress::Completed(_)) => {
                        record_exec_answer(result, &call.key, ExecJournal::completed(descriptor));
                        answered = true;
                    }
                    Err(_) if repeat => {
                        // The old attempt and the retry budget are persisted in
                        // one write, before replay can prepare the replacement.
                        result["dispatch"][&call.key] = json!({
                            "kind":"exec","state":"queued","cutExec":descriptor
                        });
                        queued = true;
                    }
                    Err(error) => {
                        let mut saved = ExecJournal::completed(descriptor);
                        saved.error = Some(error);
                        record_exec_answer(result, &call.key, saved);
                        answered = true;
                    }
                }
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                metadata["dispatch"] = result["dispatch"].clone();
                if let Some(object) = metadata.as_object_mut() {
                    object.remove("journal");
                }
            });
        }
        let action = exec_tick_action(answered, queued);
        if action == ExecTick::Answered {
            self.resume_after_exec(id, source);
        }
        action
    }

    /// Admission-only replay must not invalidate an admitted host operation's
    /// Waiting-state checkpoint (in particular a poll's schema correction).
    /// Hold the existing inflight gate through the claim.
    pub(in crate::workflows) fn retry_exec_admission(&self, id: &str) {
        let inflight = self
            .inflight
            .lock()
            .expect("workflow dispatch state is not poisoned");
        self.retry_exec_admission_locked(id, &inflight);
    }

    /// The last finite host operation gives queued native work another chance
    /// before the next periodic tick can arm another poll.
    pub(in crate::workflows) fn finish_host_operation(&self, key: &str) {
        let mut inflight = self
            .inflight
            .lock()
            .expect("workflow dispatch state is not poisoned");
        if let Some(id) = inflight.remove(key) {
            self.retry_exec_admission_locked(&id, &inflight);
        }
    }

    fn retry_exec_admission_locked(&self, id: &str, inflight: &BTreeMap<String, String>) {
        if host_operation_blocks_native_admission(inflight, id) {
            return;
        }
        let Some(job) = self.jobs.get(id).ok().flatten() else {
            return;
        };
        if job.state != super::super::JobState::Waiting {
            return;
        }
        let Some(result) = job.result else {
            return;
        };
        if !has_queued_native_admission(&result) {
            return;
        }
        if let Some(source) = result["source"].as_str() {
            self.resume_after_exec(id, source);
        }
    }

    pub(in crate::workflows) fn validate_resume_outputs(
        &self,
        job: &super::super::JobRecord,
    ) -> Result<(), &'static str> {
        let descriptors = exec_descriptors(job);
        if descriptors.is_empty() {
            return Ok(());
        }
        let executor = self.native_exec.as_ref().ok_or("exec_not_authorized")?;
        for descriptor in descriptors {
            let snapshot = executor
                .store
                .status(&descriptor.execution_id)
                .map_err(|_| "exec_reconcile_required")?;
            if snapshot.record.receipt.is_some()
                && executor
                    .store
                    .read_output(&descriptor.execution_id)
                    .is_err()
            {
                return Err("exec_reconcile_required");
            }
        }
        Ok(())
    }

    pub(in crate::workflows) fn exec_status(&self, job: &super::super::JobRecord) -> Vec<Value> {
        let owner = self.exec_owner_for(job);
        exec_descriptors(job).into_iter().map(|descriptor| {
            owner.as_ref().map_err(Clone::clone).and_then(|owner| self.native_exec.as_ref().expect("authorized executor").status(owner, &job.id, &descriptor))
                .unwrap_or_else(|error| json!({"kind":"exec","executionId":descriptor.execution_id,"state":"reconcile_required","error":error}))
        }).collect()
    }

    /// False means termination remains unconfirmed. Keep Cancelling durable and
    /// let the existing tick reconcile; never report success from a signal send.
    pub(in crate::workflows) fn cancel_exec_calls(&self, job: &super::super::JobRecord) -> bool {
        let owner = self.exec_stop_owner_for(job);
        let mut descriptors = exec_dispatch(job);
        let pending = job
            .result
            .as_ref()
            .and_then(|result| result["pending"].as_array());
        for call in pending
            .into_iter()
            .flatten()
            .filter(|call| call["kind"] == "exec")
        {
            let Some(key) = call["key"].as_str() else {
                return false;
            };
            if descriptors.contains_key(key) {
                continue;
            }
            let Some(hash) = call["args"]["optionsHash"].as_str() else {
                return false;
            };
            let dispatch = job.result.as_ref().map_or(&Value::Null, |result| &result["dispatch"][key]);
            let requested_key = attempt_key(key, dispatch);
            let recovered = owner.as_ref().map_err(Clone::clone).and_then(|owner| {
                self.native_exec
                    .as_ref()
                    .expect("authorized executor")
                    .recover_descriptor(
                        owner,
                        &job.id,
                        &requested_key,
                        hash,
                        job.metadata
                            .as_ref()
                            .and_then(|meta| meta["native_exec_policy"].as_str())
                            .unwrap_or_default(),
                    )
            });
            match recovered {
                Ok(Some(descriptor)) => {
                    descriptors.insert(key.into(), descriptor);
                }
                Ok(None) => (),
                Err(error)
                    if self.native_exec.is_none()
                        && error.code == "exec_not_authorized"
                        && !job
                            .metadata
                            .as_ref()
                            .is_some_and(|metadata| metadata["native_exec_policy"].is_string()) => {
                }
                Err(_) => return false,
            }
        }
        let mut complete = true;
        for (step_key, descriptor) in descriptors {
            let outcome = owner.as_ref().map_err(Clone::clone).and_then(|owner| {
                self.native_exec
                    .as_ref()
                    .expect("authorized executor")
                    .cancel_accepted(owner, &job.id, &descriptor)
            });
            let mut settled = false;
            let saved = self.jobs.update(&job.id, |job| {
                if job.state != super::super::JobState::Cancelling { return; }
                let Some(result) = job.result.as_mut() else { return; };
                result["dispatch"][&step_key]["nativeExec"] = json!(descriptor);
                match &outcome {
                    Ok(ExecCancellation::Stopped(status)) => {
                        record_exec_answer(result, &step_key, cancellation_receipt(descriptor.clone(), status));
                        result["dispatch"][&step_key]["status"] = status.clone();
                        settled = true;
                    }
                    Ok(ExecCancellation::Pending(status)) => {
                        result["dispatch"][&step_key]["status"] = status.clone();
                    }
                    Err(error) => {
                        result["dispatch"][&step_key]["status"] = json!({"kind":"exec","executionId":descriptor.execution_id,"state":"reconcile_required","error":error});
                        job.status_message = Some("native process cancellation requires reconciliation".into());
                        if let Some(metadata) = &mut job.metadata
                            && let Some(intent) = failed_finalization(&metadata["native_finalization"], error)
                        {
                            metadata["native_finalization"] = json!(intent);
                            let mut receipt = ExecJournal::completed(descriptor.clone());
                            receipt.error = Some(error.clone());
                            record_exec_answer(result, &step_key, receipt);
                            // Termination is not confirmed. The run can fail
                            // honestly but the process store retains its slot.
                            settled = true;
                        }
                    }
                }
                if let Some(metadata) = &mut job.metadata {
                    metadata["dispatch"] = result["dispatch"].clone();
                    if let Some(object) = metadata.as_object_mut() {
                        object.remove("journal");
                    }
                }
            });
            if !matches!(saved, Ok(Some(_))) || !settled {
                complete = false;
            }
        }
        complete
    }
}
