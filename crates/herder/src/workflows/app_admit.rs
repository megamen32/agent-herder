use super::*;

struct AdmissionError {
    code: &'static str,
    detail: Option<io::Error>,
}

impl From<&'static str> for AdmissionError {
    fn from(code: &'static str) -> Self {
        Self { code, detail: None }
    }
}

impl WorkflowApplication {
    #[cfg(test)]
    pub(super) fn start_run(
        &self,
        name: String,
        source: String,
        args: Value,
    ) -> Result<JobRecord, &'static str> {
        self.start_run_with_limit(name, source, args, None, None)
    }

    #[cfg(test)]
    pub(super) fn start_run_with_limit(
        &self,
        name: String,
        source: String,
        args: Value,
        cpu_limit: Option<u64>,
        leader: Option<Value>,
    ) -> Result<JobRecord, &'static str> {
        self.admit_workflow_run_with_leader(name, source, args, cpu_limit, None, None, leader, None)
    }

    pub(super) fn start_run_with_request_key(
        &self,
        name: String,
        source: String,
        args: Value,
        cpu_limit: Option<u64>,
        manual_key: Option<String>,
    ) -> Result<JobRecord, &'static str> {
        self.admit_workflow_run(name, source, args, cpu_limit, manual_key, None)
    }

    #[cfg(test)]
    pub(super) fn start_selected_workflow(
        &self, selected: WorkflowDefinition, args: Value, cpu_limit: Option<u64>, manual_key: Option<String>,
    ) -> Result<JobRecord, &'static str> {
        self.workflows.admit_selected(selected, None, |selected| {
            self.start_run_with_request_key(selected.name, selected.source, args, cpu_limit, manual_key)
        })?.ok_or("workflow_automation_disabled")
    }

    pub(super) fn admit_workflow_run(
        &self,
        name: String,
        source: String,
        args: Value,
        cpu_limit: Option<u64>,
        manual_key: Option<String>,
        cron: Option<&CronOccurrence>,
    ) -> Result<JobRecord, &'static str> {
        self.admit_workflow_run_with_leader(name, source, args, cpu_limit, manual_key, cron, None, None)
    }

    pub(super) fn admit_workflow_run_with_leader(
        &self, name: String, source: String, args: Value, cpu_limit: Option<u64>,
        manual_key: Option<String>, cron: Option<&CronOccurrence>, leader: Option<Value>, cost_caller: Option<&str>,
    ) -> Result<JobRecord, &'static str> {
        self.admit_with_diagnostic(name, source, args, cpu_limit, manual_key, cron, leader, cost_caller)
            .map_err(|error| error.code)
    }

    pub(super) fn admit_cron_run(
        &self, workflow: &WorkflowDefinition, occurrence: &CronOccurrence,
    ) -> Result<JobRecord, String> {
        self.admit_with_diagnostic(
            workflow.name.clone(), workflow.source.clone(), occurrence.event(), None, None, Some(occurrence), None, None,
        ).map_err(|error| match error.detail {
            Some(detail) => format!("{}: {detail}", error.code),
            None => error.code.into(),
        })
    }

    fn admit_with_diagnostic(
        &self, name: String, source: String, args: Value, cpu_limit: Option<u64>,
        manual_key: Option<String>, cron: Option<&CronOccurrence>, leader: Option<Value>, cost_caller: Option<&str>,
    ) -> Result<JobRecord, AdmissionError> {
        if manual_key.as_ref().is_some_and(|key| key.is_empty() || key.len() > 200) { return Err("workflow_request_key_invalid".into()); }
        let args_key = format!(
            "{}{}{}",
            digest(args.to_string().as_bytes()),
            cpu_limit.map(|n| format!(":cpu:{n}")).unwrap_or_default(),
            leader
                .as_ref()
                .map(|leader| format!(":leader:{}", digest(leader.to_string().as_bytes())))
                .unwrap_or_default()
        );
        let definition_revision = if let Some(cron) = cron {
            cron.definition_revision
        } else {
            self.workflows
                .get(&name)
                .map_err(|_| "workflow_store_unavailable")?
                .filter(|definition| definition.source == source)
                .map_or(0, |definition| definition.revision)
        };
        let lifetime = self.workflows.read().map_err(|_| "workflow_store_unavailable")?
            .deleted_workflow_revisions.get(&name).copied();
        let default_key = |args: &str| match lifetime {
            Some(deleted) => format!("{name}:lifetime:{deleted}:revision:{definition_revision}:default:{args}"),
            None => format!("{name}:revision:{definition_revision}:default:{args}"),
        };
        // The pre-revision key is a compatibility lookup, not a new
        // admission. Its persisted receipt must prove this exact revision.
        let previous_default_key = |args: &str| match lifetime {
            Some(deleted) => format!("{name}:lifetime:{deleted}:default:{args}"),
            None => format!("{name}:default:{args}"),
        };
        let derived_key = cron.map_or_else(
            || default_key(&args_key),
            |occurrence| occurrence.request_key(&name),
        );
        let request_key = manual_key.as_ref().map_or(derived_key, |key| format!("{name}:manual:{}", digest(key.as_bytes())));
        let mut args = normalize_workflow_args(args);
        if name == "coderabbit-fix"
            && let Some(args) = args.as_object_mut()
        {
            args.remove("comment_id");
        }
        let normalized_digest = digest(args.to_string().as_bytes());
        let blocks = self
            .blocks
            .list()
            .map_err(|_| "workflow_store_unavailable")?;
        let source = compile_workflow(&compose_source(&blocks, &source))
            .map_err(|error| AdmissionError { code: "workflow_compile_failed", detail: Some(error) })?;
        if cron.is_none() && manual_key.is_none() {
            let legacy_raw_key = format!("{name}:{args_key}");
            let normalized_key = default_key(&normalized_digest);
            let legacy_normalized_key = format!("{name}:{normalized_digest}");
            let previous_raw_key = previous_default_key(&args_key);
            let previous_normalized_key = previous_default_key(&normalized_digest);
            let known = [&request_key, &legacy_raw_key, &normalized_key, &legacy_normalized_key,
                &previous_raw_key, &previous_normalized_key];
            let jobs = self.jobs.list_keyed(|key| known.iter().any(|known| *known == key))
                .map_err(|_| "workflow_store_unavailable")?;
            let current_lifetime = |job: &&JobRecord| lifetime.is_none_or(|deleted| {
                job.metadata.as_ref().is_some_and(|metadata| {
                    metadata["definition_lifetime"].as_u64() == Some(deleted)
                        || metadata["definition_revision"].as_u64().is_some_and(|revision| revision > deleted)
                })
            });
            let current_jobs = jobs.iter().filter(current_lifetime);
            if let Some(job) = current_jobs.clone()
                .find(|job| job.kind == "workflow" && job.request_key == request_key)
            {
                return Ok(job.clone());
            }
            let legacy_manual = current_jobs.clone().filter(|job| {
                job.kind == "workflow" && !job.metadata.as_ref().is_some_and(|metadata| {
                    metadata["cron_automation_revision"].is_u64()
                }) && job.metadata.as_ref().and_then(|metadata| metadata["definition_revision"].as_u64())
                    .unwrap_or(0) == definition_revision
            });
            if let Some(job) = legacy_manual.clone().find(|job| job.request_key == previous_raw_key)
                .or_else(|| legacy_manual.clone().find(|job| job.request_key == legacy_raw_key))
            {
                return Ok(job.clone());
            }
            if cpu_limit.is_none() && leader.is_none() {
                if let Some(job) = current_jobs.clone().find(|job| job.kind == "workflow" && job.request_key == normalized_key)
                    .or_else(|| legacy_manual.clone().find(|job| job.request_key == previous_normalized_key))
                    .or_else(|| legacy_manual.clone().find(|job| job.request_key == legacy_normalized_key))
                {
                    return Ok(job.clone());
                }
            }
        }
        // Admission and its exact compiled source are one durable write. A
        // Queued run has not claimed a guest step and can safely be recovered.
        let mut metadata = json!({
            "cost_caller": cost_caller,
            "args": args,
            "source": source,
            "workflow": name,
            "workflow_name": name,
            "definition_revision": definition_revision,
            "definition_lifetime": lifetime,
            "stable_ask_keys": true,
            "encoded_step_names": true,
            "requested_cpu_limit_ms": cpu_limit,
            "cpu_limit_ms": cpu_limit,
            "cpu_ms": 0
        });
        if let Some(leader) = leader_from_run(leader.as_ref(), &source)? {
            metadata["leader"] = leader;
        }
        if let Some(cron) = cron {
            metadata["cron_automation_revision"] = json!(cron.automation_revision);
        }
        if let Some(instance) = self.owner_instance() {
            metadata["owner_instance_id"] = json!(instance);
        }
        if let Some(principal) = self.owner_principal() {
            metadata["owner_principal"] = json!(principal);
        }
        if let Some(executor) = &self.native_exec {
            metadata["native_exec_policy"] = json!(executor.policy_generation());
            metadata["stable_exec_order"] = json!(true);
            metadata["native_exec_protocol"] = json!(1);
        }
        if name == "coderabbit-fix"
            && let Some(identity) = worktree_identity(&args["worktree"])
        {
            metadata["worktree_identity"] = json!(identity);
        }
        let (job, created) = self
            .jobs
            .admit(
                "workflow",
                request_key,
                None,
                Some(metadata.clone()),
                |job| name == "coderabbit-fix" && repair_conflicts(job, &metadata, false),
            )
            .map_err(|error| match error.kind() {
                io::ErrorKind::WouldBlock => "coderabbit_pr_busy",
                _ => "workflow_store_unavailable",
            })?;
        // A retry returns the admitted run as it is: replaying it would repeat its effects.
        if !created {
            if manual_key.is_some() && job.metadata.as_ref().is_none_or(|existing| {
                let requested = existing.get("requested_cpu_limit_ms").unwrap_or(&existing["cpu_limit_ms"]);
                existing["args"] != metadata["args"] || requested != &metadata["requested_cpu_limit_ms"]
                    || existing["leader"] != metadata["leader"]
                    || existing["definition_revision"].as_u64().unwrap_or(0) != definition_revision
                    || existing["definition_lifetime"].as_u64() != lifetime
            }) {
                return Err("workflow_request_key_conflict".into());
            }
            return Ok(job);
        }
        let id = job.id.clone();
        self.spawn_advance(id, source, Journal::new());
        Ok(job)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn admit_finding(
        &self,
        repo: u64,
        comment: u64,
        delivery: String,
        args: Value,
    ) -> Result<JobRecord, &'static str> {
        let repair = self
            .isolated_repair
            .as_ref()
            .ok_or("coderabbit_isolated_repair_disabled")?;
        let request_key = format!("coderabbit-fix:github:{repo}:{comment}");
        // A redelivery of an admitted finding gets its original receipt, even
        // if the separately pinned head or policy has since changed.
        if let Some(job) = self
            .jobs
            .list_keyed(|key| key == request_key)
            .map_err(|_| "workflow_store_unavailable")?
            .into_iter()
            .find(|job| job.kind == "workflow" && job.request_key == request_key)
        {
            return Ok(job);
        }
        let policy = repair
            .pin(&args)
            .map_err(|_| "coderabbit_owner_policy_mismatch")?;
        let identity =
            worktree_identity(&args["worktree"]).ok_or("coderabbit_snapshot_unavailable")?;
        let mut metadata = json!({
            "args":args, "worktree_identity":identity, "isolated_policy":policy,
            "github":{"repository_id":repo,"comment_id":comment,"delivery":delivery},
        });
        if let Some(host) = &self.host {
            metadata["owner_instance_id"] = json!(host.instance_ref);
        }
        self.jobs
            .admit("workflow", request_key, None, Some(metadata), |job| {
                let existing = job.metadata.as_ref().unwrap_or(&Value::Null);
                existing["github"]["repository_id"].as_u64() == Some(repo)
                    && existing["github"]["delivery"].as_str() == Some(&delivery)
            })
            .map(|(job, _)| job)
            .map_err(|error| match error.kind() {
                io::ErrorKind::WouldBlock => "coderabbit_delivery_conflict",
                _ => "workflow_store_unavailable",
            })
    }

    pub(super) fn trigger_event(&self, event: &Value) -> Result<Vec<JobRecord>, &'static str> {
        self.workflows
            .webhook_workflows(event)
            .map_err(|_| "workflow_store_unavailable")?
            .into_iter()
            .try_fold(Vec::new(), |mut runs, workflow| {
                if workflow.name != "coderabbit-fix"
                    && let Some(run) = self.workflows.admit_selected(workflow, Some(event), |selected| {
                        self.start_run_with_request_key(selected.name, selected.source, event.clone(), None, None)
                    })?
                {
                    runs.push(run);
                }
                Ok(runs)
            })
    }
}
