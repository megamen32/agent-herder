use super::*;

impl WorkflowApplication {
    pub(super) const INLINE_ARTIFACT_BYTES: usize = 64 * 1024;

    pub(super) fn store_artifact(&self, run_id: &str, call: &PendingCall) -> Result<Value, String> {
        let id = call.args["id"]
            .as_str()
            .filter(|id| {
                !id.is_empty()
                    && id.len() <= 128
                    && id.chars().all(|character| {
                        character.is_ascii_alphanumeric() || "._-".contains(character)
                    })
            })
            .ok_or_else(|| {
                "artifact id must use only letters, numbers, '.', '_' or '-'".to_owned()
            })?;
        let options = &call.args["options"];
        let title = options["title"]
            .as_str()
            .filter(|title| !title.trim().is_empty())
            .ok_or_else(|| "artifact title is required".to_owned())?;
        let kind = options["kind"]
            .as_str()
            .filter(|kind| matches!(*kind, "markdown" | "json"))
            .ok_or_else(|| "artifact kind must be markdown or json".to_owned())?;
        let content = call.args["content"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| {
                serde_json::to_string_pretty(&call.args["content"])
                    .unwrap_or_else(|_| call.args["content"].to_string())
            });
        let bytes = content.len();
        let mut artifact = json!({
            "id":id,
            "title":title,
            "description":options.get("description").cloned().unwrap_or(Value::Null),
            "kind":kind,
            "bytes":bytes,
            "primary":options["primary"].as_bool().unwrap_or(false),
        });
        if bytes > Self::INLINE_ARTIFACT_BYTES {
            static VERSION: AtomicU64 = AtomicU64::new(0);
            let directory = self.run_directory.join(run_id);
            fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
            let path = directory.join(format!(
                "{id}-{}-{}-{}.{}",
                std::process::id(),
                unix_ms(),
                VERSION.fetch_add(1, Ordering::Relaxed),
                if kind == "json" { "json" } else { "md" }
            ));
            let temporary = path.with_extension("tmp");
            fs::write(&temporary, content.as_bytes()).map_err(|error| error.to_string())?;
            fs::rename(&temporary, &path).map_err(|error| error.to_string())?;
            artifact["path"] = json!(path);
        } else {
            artifact["content"] = json!(content);
        }
        let previous_path = self
            .jobs
            .get(run_id)
            .ok()
            .flatten()
            .and_then(|job| job.metadata)
            .and_then(|metadata| {
                metadata["artifacts"][id]["path"]
                    .as_str()
                    .map(str::to_owned)
            });
        let mut accepted = false;
        self.jobs
            .update(run_id, |job| {
                if job.state.terminal() {
                    return;
                }
                let result = job.result.get_or_insert_with(|| json!({}));
                if !result.is_object() {
                    *result = json!({});
                }
                result["artifacts"][id] = artifact.clone();
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                metadata["artifacts"][id] = artifact.clone();
                accepted = true;
            })
            .map_err(|error| error.to_string())?;
        if !accepted {
            if let Some(path) = artifact["path"].as_str() {
                let _ = fs::remove_file(path);
            }
            return Err("workflow run no longer accepts artifacts".into());
        }
        if let Some(path) =
            previous_path.filter(|path| Some(path.as_str()) != artifact["path"].as_str())
        {
            let _ = fs::remove_file(path);
        }
        Ok(artifact)
    }

    pub(super) fn artifact_content(&self, run_id: &str, id: &str) -> Result<Value, &'static str> {
        let job = self
            .jobs
            .get(run_id)
            .map_err(|_| "workflow_store_unavailable")?
            .ok_or("workflow_run_not_found")?;
        let artifact = job
            .metadata
            .as_ref()
            .and_then(|metadata| metadata["artifacts"].get(id))
            .ok_or("workflow_artifact_not_found")?;
        let content = artifact["content"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| {
                artifact["path"]
                    .as_str()
                    .and_then(|path| {
                        let run_directory = self.run_directory.join(run_id).canonicalize().ok()?;
                        let path = Path::new(path).canonicalize().ok()?;
                        path.starts_with(run_directory).then_some(path)
                    })
                    .and_then(|path| fs::read_to_string(path).ok())
            })
            .ok_or("workflow_artifact_unavailable")?;
        Ok(json!({"artifact": {
            "id":id,
            "title":artifact["title"],
            "description":artifact["description"],
            "kind":artifact["kind"],
            "bytes":artifact["bytes"],
            "primary":artifact["primary"],
            "content":content,
        }}))
    }

    pub async fn call_jobs(
        &self,
        identity: &ConnectionIdentity,
        request: catalog::Request,
    ) -> Option<CallToolResult> {
        if !workflow_caller_allowed(native_exec::principal(identity), self.owner_principal()) {
            return Some(Self::error("unauthorized"));
        }
        if let catalog::Request::JobList(input) = &request {
            return Some(match self.jobs.list() {
                Ok(mut jobs) => {
                    jobs.retain(|job| {
                        self.caller_owns_job(identity, job) && self.authorize_exec_job(job).is_ok()
                    });
                    if let Some(limit) = input.limit {
                        jobs.truncate(limit as usize);
                    }
                    CallToolResult::structured(json!({"jobs":jobs}))
                }
                Err(_) => Self::error("job_store_unavailable"),
            });
        }
        let (id, cancelling) = match &request {
            catalog::Request::JobGet(input) => (input.job_id.clone(), false),
            catalog::Request::JobCancel(input) => (input.job_id.clone(), true),
            _ => return None,
        };
        let job = match self.jobs.get(&id) {
            Ok(Some(job)) => job,
            Ok(None) => return Some(Self::error("job_not_found")),
            Err(_) => return Some(Self::error("job_store_unavailable")),
        };
        if !self.caller_owns_job(identity, &job) {
            return Some(Self::error("unauthorized"));
        }
        if let Err(error) = self.authorize_exec_job(&job) {
            return Some(CallToolResult::structured_error(json!(error)));
        }
        let response = self.jobs.call(identity, request).await;
        if cancelling
            && self
                .jobs
                .get(&id)
                .ok()
                .flatten()
                .is_some_and(|job| job.state == JobState::Cancelling)
        {
            self.abort(&id);
        }
        response
    }

    pub(super) fn child_session_title(&self, id: &str, key: &str, args: &Value) -> String {
        let job = self.jobs.get(id).ok().flatten();
        let workflow = job
            .as_ref()
            .and_then(|job| {
                job.metadata
                    .as_ref()
                    .and_then(|metadata| metadata["workflow_name"].as_str())
                    .or_else(|| job.request_key.split(':').next())
            })
            .unwrap_or("workflow");
        let step = key.strip_prefix("step:").and_then(|key| {
            key.split_once('@')
                .map(|(path, _)| workflows_core::resume::decode_step_name(&path.replace('#', " · #")))
        });
        let phase = step.as_deref().or_else(|| {
            job.as_ref()
                .and_then(|job| job.metadata.as_ref())
                .and_then(|metadata| metadata["events"].as_array())
                .and_then(|events| events.iter().rev().find(|event| event["kind"] == "phase"))
                .and_then(|event| event["value"].as_str())
        });
        child_title(workflow, phase, args["prompt"].as_str().unwrap_or_default())
    }
}
