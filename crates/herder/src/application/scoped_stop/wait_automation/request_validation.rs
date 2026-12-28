use super::*;

impl WaitAutomationApplication {
    pub(super) fn validate_request(rule: &catalog::AutomationRule, key: &str) -> Result<()> {
        resume_after::validate_binding(rule)?;
        if !wait_sources::valid_id(key) {
            return Err("invalid_request");
        }
        let message = match rule {
            catalog::AutomationRule::Timer { wake_message, .. } => wake_message,
            catalog::AutomationRule::SessionCompletion {
                dependencies,
                wake_message,
                ..
            } => {
                if dependencies.is_empty() || dependencies.len() > 32 {
                    return Err("invalid_dependencies");
                }
                let mut unique = HashSet::new();
                if dependencies
                    .iter()
                    .any(|d| !wait_sources::valid_id(d) || !unique.insert(d))
                {
                    return Err("invalid_dependencies");
                }
                wake_message
            }
            catalog::AutomationRule::FileObservation { wake_message, .. }
            | catalog::AutomationRule::UrlObservation { wake_message, .. }
            | catalog::AutomationRule::WorkflowRunCompletion { wake_message, .. }
            | catalog::AutomationRule::CronSchedule { wake_message, .. }
            | catalog::AutomationRule::WebhookEvent { wake_message, .. } => wake_message,
            _ => return Err("unsupported"),
        };
        if message.trim().is_empty() || message.len() > 16384 {
            return Err("invalid_request");
        }
        Ok(())
    }
    pub(super) fn validate_external(rule: &catalog::AutomationRule) -> Result<()> {
        let source = match rule {
            catalog::AutomationRule::Timer { .. }
            | catalog::AutomationRule::SessionCompletion { .. } => return Ok(()),
            catalog::AutomationRule::FileObservation { path, .. } => {
                if path.is_empty() || path.len() > 4096 {
                    return Err("invalid_request");
                }
                0
            }
            catalog::AutomationRule::UrlObservation { url, .. } => {
                reqwest::Url::parse(url).map_err(|_| "invalid_request")?;
                1
            }
            catalog::AutomationRule::WorkflowRunCompletion { run_id, .. } => {
                if !wait_sources::valid_id(run_id) {
                    return Err("invalid_request");
                }
                2
            }
            catalog::AutomationRule::CronSchedule {
                expression,
                timezone,
                ..
            } => {
                if timezone != "UTC" {
                    return Err("invalid_timezone");
                }
                if parse_cron(expression).is_err() {
                    return Err("invalid_cron");
                }
                3
            }
            catalog::AutomationRule::WebhookEvent { source, token, .. } => {
                if !wait_sources::valid_id(source) || !wait_sources::valid_id(token) {
                    return Err("invalid_request");
                }
                4
            }
            _ => return Err("unsupported"),
        };
        let _ = source;
        Ok(())
    }

    pub(super) async fn initial_observation(
        &self,
        original: &catalog::AutomationRule,
    ) -> Result<Option<Value>> {
        match original {
            catalog::AutomationRule::FileObservation { path, .. } => {
                let metadata = fs::metadata(path);
                let revision = match metadata {
                    Ok(metadata) => {
                        let mode = std::os::unix::fs::MetadataExt::mode(&metadata);
                        let size = metadata.len();
                        let modified = metadata
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_millis() as u64);
                        serde_json::json!({
                            "size": size,
                            "mode": mode,
                            "modified_unix_ms": modified,
                        })
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        serde_json::json!({"missing": true})
                    }
                    Err(_) => return Err("file_source_unavailable"),
                };
                Ok(Some(revision))
            }
            catalog::AutomationRule::UrlObservation { url, .. } => {
                let observation = UrlObservation::observe(url).await?;
                match &observation {
                    UrlObservation::Response { .. } => Ok(Some(json!({"response": true}))),
                    UrlObservation::Error { reason, .. } => {
                        if reason == "invalid_url" || reason == "request_unavailable" {
                            return Err("url_source_unavailable");
                        }
                        Ok(None)
                    }
                }
            }
            _ => Ok(None),
        }
    }

    pub(super) async fn external_condition(
        &self,
        identity: &ConnectionIdentity,
        rule: &WaitRule,
    ) -> Result<Option<Value>> {
        if self.intent_state(rule)?.is_some() {
            return Ok(None);
        }
        match &rule.rule {
            catalog::AutomationRule::FileObservation { path, .. } => {
                let metadata = fs::metadata(path);
                let revision = match metadata {
                    Ok(metadata) => {
                        let mode = std::os::unix::fs::MetadataExt::mode(&metadata);
                        let size = metadata.len();
                        let modified = metadata
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_millis() as u64);
                        serde_json::json!({
                            "size": size,
                            "mode": mode,
                            "modified_unix_ms": modified,
                        })
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        serde_json::json!({"missing": true})
                    }
                    Err(_) => return Err("file_source_unavailable"),
                };
                let captured = rule.baseline.clone().ok_or("invalid_file_observation")?;
                if captured != revision {
                    return Ok(Some(
                        serde_json::json!({"kind":"file","path":path,"before":captured,"after":revision}),
                    ));
                }
                Ok(None)
            }
            catalog::AutomationRule::UrlObservation { url, .. } => {
                let observation = UrlObservation::observe(url).await?;
                let _ = &observation;
                match &observation {
                    UrlObservation::Response { .. } => {
                        return Ok(Some(
                            serde_json::json!({"kind":"url","url":url,"observation":observation.evidence()}),
                        ));
                    }
                    UrlObservation::Error { reason, .. } => {
                        if reason == "invalid_url" || reason == "request_unavailable" {
                            return Err("url_source_unavailable");
                        }
                    }
                }
                Ok(None)
            }
            catalog::AutomationRule::WorkflowRunCompletion { run_id, .. } => {
                let job = self
                    .job_registry(identity)?
                    .get(run_id)
                    .map_err(|_| "workflow_store_unavailable")?
                    .ok_or("workflow_run_not_found")?;
                workflow_completion_evidence(
                    &job,
                    self.principal(identity)?,
                    &self.source.instance.instance_id,
                )
            }
            catalog::AutomationRule::WebhookEvent { .. } => Ok(None),
            _ => Ok(None),
        }
    }
}
