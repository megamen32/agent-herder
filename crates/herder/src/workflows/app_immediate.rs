use super::*;

pub(super) fn delivery_key(owner: &str, instance: &str, workflow: &str, key: &str) -> String {
    let scope = json!([owner, instance, workflow, key]);
    format!("workflow-key:{}", digest(scope.to_string().as_bytes()))
}

impl WorkflowApplication {
    pub(super) async fn execute_immediate(&self, run_id: &str, call: &PendingCall) -> Result<Value, String> {
        #[cfg(test)]
        if call.kind == "browser" && let Some(relay) = &self.browser_test_call {
            return browser_relay_outcome(relay(call));
        }
        #[cfg(test)]
        if matches!(call.kind.as_str(), "http" | "browser")
            && let Some(effect) = &self.immediate_test_effect
        {
            effect();
            return Ok(Value::Null);
        }
        #[cfg(test)]
        if call.kind == "autopilot.run" && let Some(effect) = &self.immediate_test_effect {
            effect();
        }
        let Some(host) = &self.host else {
            if !call.kind.starts_with("state.") {
                return Err("workflow host is unavailable".into());
            }
            return self.execute_state(run_id, call);
        };
        match call.kind.as_str() {
            "mcp" => {
                let target = call.args["target"]
                    .as_str()
                    .ok_or_else(|| "mcp target is required".to_owned())?;
                let tool = call.args["tool"]
                    .as_str()
                    .ok_or_else(|| "mcp tool is required".to_owned())?;
                let args = call.args.get("args").cloned().unwrap_or(Value::Null);
                let relay = host.mcp.relay()?;
                relay.call(target, tool, args).await.map_err(str::to_owned)
            }
            "deliver" => {
                let session_ref = call.args["session_ref"]
                    .as_str()
                    .or_else(|| call.args["sessionRef"].as_str())
                    .ok_or_else(|| "deliver session_ref is required".to_owned())?;
                let message = call.args["message"]
                    .as_str()
                    .ok_or_else(|| "deliver message is required".to_owned())?;
                let key = match call.args.get("request_key") {
                    None => format!("workflow:{}", call.key),
                    Some(value) => {
                        let key = value.as_str().filter(|k| !k.trim().is_empty()).ok_or("empty delivery key")?;
                        let (workflow, _) = self.workflow_identity_for_run(run_id)?;
                        delivery_key(self.owner_principal().ok_or("missing workflow owner")?, &host.instance_ref, &workflow, key)
                    }
                };
                self.deliver_value(host, session_ref, message, &key)
                    .await
            }
            "callback" => {
                let session_ref = call.args["sessionId"]
                    .as_str()
                    .ok_or_else(|| "callback sessionId is required".to_owned())?;
                let message = call.args["text"]
                    .as_str()
                    .ok_or_else(|| "callback text is required".to_owned())?;
                let callback = host
                    .callback
                    .as_ref()
                    .ok_or_else(|| "cloud callback is unavailable".to_owned())?;
                callback.send(session_ref, message, &call.key)
            }
            "git" if call.args["op"] == "pull" => {
                let url = call.args["url"].as_str().ok_or("git pull url is required")?;
                autopilot::pull(url, std::path::Path::new("gh")).await
            }
            "git" => {
                let path = call.args["path"]
                    .as_str()
                    .ok_or_else(|| "git path is required".to_owned())?;
                let main = call.args["main"].as_str().unwrap_or("main");
                match call.args["op"].as_str() {
                    Some("branches") => {
                        match tokio::time::timeout(GIT_TIMEOUT, git_branches(path, main)).await {
                            Ok(report) => report,
                            Err(_) => Err("git branches timed out after 20 s".to_owned()),
                        }
                    }
                    Some("diff") => {
                        let Some(base) = call.args["base"].as_str() else {
                            return Err("git diff base is required".into());
                        };
                        let Some(head) = call.args["head"].as_str() else {
                            return Err("git diff head is required".into());
                        };
                        let files = match call.args.get("files") {
                            None | Some(Value::Null) => None,
                            Some(Value::Array(files)) => Some(
                                files
                                    .iter()
                                    .map(|file| {
                                        file.as_str().map(str::to_owned).ok_or_else(|| {
                                            "git diff files must be an array of strings".to_owned()
                                        })
                                    })
                                    .collect::<Result<Vec<_>, _>>()?,
                            ),
                            Some(_) => {
                                return Err("git diff files must be an array of strings".into());
                            }
                        };
                        let max_bytes = call.args["max_bytes"]
                            .as_u64()
                            .map(|value| value.min(1_000_000) as usize)
                            .unwrap_or(GIT_DIFF_DEFAULT_LIMIT);
                        let full = call.args["full"].as_bool().unwrap_or(false);
                        match tokio::time::timeout(
                            GIT_TIMEOUT,
                            git_diff(path, base, head, files, max_bytes, full),
                        )
                        .await
                        {
                            Ok(report) => report,
                            Err(_) => Err("git diff timed out after 20 s".to_owned()),
                        }
                    }
                    Some(other) => Err(format!("git operation '{other}' is not supported")),
                    None => Err("git op is required".to_owned()),
                }
            }
            "autopilot.tick" => {
                super::autopilot::tick_edge::run_native(self, super::util::unix_ms()).await
            }
            "autopilot.run" => super::autopilot::tick_edge::run_chat(self, &call.args),
            "herder" => {
                let tool = call.args["tool"]
                    .as_str()
                    .ok_or_else(|| "herder tool is required".to_owned())?;
                let Some(arguments) = call.args["args"].as_object() else {
                    return Err("herder args must be an object".to_owned());
                };
                // The owner's words that let a letter through a mail border are not a script's to give.
                if matches!(tool, "mailbox_post" | "goal_set") && arguments.contains_key("ownerSaid") {
                    return Err(format!("herder() refused {tool}: the owner's words are not a script's to give"));
                }
                let mut input = Value::Object(arguments.clone());
                #[cfg(unix)]
                if memory_tidy::handles(tool) {
                    return self.memory_tidy(run_id, tool, input).await;
                }
                if tool == "goal_list" && input["start"].is_number() {
                    input["runId"] = Value::String(run_id.to_owned());
                }
                if tool == "goal_set" && input["answer"].is_object() {
                    self.guard_hand_out_answer(run_id, &mut input);
                }
                let deprecated = catalog::legacy_deprecation(tool, &input);
                let dispatched = match catalog::dispatch(tool, input) {
                    Ok(dispatched) => dispatched,
                    Err(catalog::DispatchError::InvalidInput(error)) => {
                        return Err(format!("herder {tool} read is not valid: {error}"));
                    }
                    Err(catalog::DispatchError::InvalidArguments(error)) => {
                        return Err(format!("herder {tool} read is not valid: {error}"));
                    }
                    Err(_) => return Err(format!("herder {tool} is not a known read")),
                };
                // Joining twice changes nothing, so a repeated step is safe. The owner's words are not a script's to give.
                let join = tool == "mailbox_join" && !arguments.contains_key("ownerSaid");
                if dispatched.access != catalog::Access::Read && tool != "goal_set" && !join {
                    if let Some(refusal) = write_refusal(tool, arguments.get("nonce")) {
                        return Err(refusal);
                    }
                }
                let selection = call.args.get("select").filter(|_| dispatched.access == catalog::Access::Read);
                let fleet_limit = matches!(&dispatched.request, catalog::Request::Session(
                    catalog::Session::Status { include_limit: Some(true), .. }));
                let reads = FLEET.get().filter(|_| fleet_limit).or_else(|| host.reads.get())
                    .ok_or_else(|| "herder reads are unavailable".to_owned())?;
                let last = crate::mcp::transport::message_last(&dispatched.request);
                let result = if super::search_read::owns(&dispatched.request) {
                    super::search_read::call(
                        self.search_read_slots.clone(),
                        reads.clone(),
                        host.identity.clone(),
                        dispatched.request,
                    )
                    .await
                    .map_err(|code| format!("herder {tool} was refused: {code}"))?
                } else {
                    tokio::time::timeout(
                        HERDER_READ_TIMEOUT,
                        reads.call(&host.identity, dispatched.request),
                    )
                    .await
                    .map_err(|_| format!("herder {tool} read exceeded 20 s"))?
                }
                .ok_or_else(|| format!("herder {tool} read is not connected"))?;
                if result.is_error == Some(true) {
                    let code = result
                        .structured_content
                        .as_ref()
                        .and_then(|value| value.get("code"))
                        .and_then(Value::as_str)
                        .unwrap_or("refused");
                    return Err(format!("herder {tool} was refused: {code}"));
                }
                let result = crate::mcp::transport::trim_message_result(result,last);
                let result = crate::mcp::transport::compact_coordination_receipt(result, tool);
                let mut value = result.structured_content.unwrap_or(Value::Null);
                if let Some(selection) = selection {
                    value = super::read_selection::select_result(value, selection);
                }
                if let Some(deprecated) = deprecated
                    && let Some(object) = value.as_object_mut()
                {
                    object.insert("deprecated".into(), deprecated);
                }
                Ok(value)
            }
            "http" => {
                let request: WorkflowHttpRequest = serde_json::from_value(call.args.clone())
                    .map_err(|_| "invalid HTTP request".to_owned())?;
                let url = validate_http_url(&request.url)?;
                let origin = url.origin().ascii_serialization();
                let identity = self.workflow_identity_for_run(run_id)?;
                let capture_origin = if request.capture_cookies {
                    if url.scheme() != "https" {
                        return Err("HTTP cookie capture requires HTTPS".into());
                    }
                    Some(origin.as_str())
                } else {
                    None
                };
                let mutation = !matches!(request.method.to_ascii_uppercase().as_str(), "GET" | "HEAD" | "OPTIONS");
                let response = execute_http_request(
                    request,
                    |secret_ref| self.resolve_secret_ref(&identity, &origin, secret_ref),
                    false,
                )
                .await?;
                if response.status >= 400 {
                    return Err(format!("HTTP request failed with status {}", response.status));
                }
                self.project_http_response(run_id, &call.key, capture_origin, response)
                    .map_err(|error| http_failure_outcome(error, mutation))
            }
            "browser" => {
                let target = call.args["target"]
                    .as_str()
                    .ok_or_else(|| "browser target is required".to_owned())?;
                let tool = call.args["tool"]
                    .as_str()
                    .ok_or_else(|| "browser tool is required".to_owned())?;
                let args = call.args.get("args").cloned().unwrap_or_else(|| json!({}));
                if !args.is_object() {
                    return Err("browser args must be an object".into());
                }
                let relay = host.mcp.relay()?;
                let (relay_tool, relay_args) = browser_mcp_request(tool, args);
                browser_relay_outcome(relay.call_with_admission(target, relay_tool, relay_args).await)
            }
            kind if kind.starts_with("state.") => self.execute_state(run_id, call),
            _ => Err("unsupported immediate workflow call".into()),
        }
    }

    pub(super) fn workflow_for_run(&self, run_id: &str) -> Result<String, String> {
        self.workflow_identity_for_run(run_id).map(|(workflow, _)| workflow)
    }

    pub(super) fn workflow_identity_for_run(&self, run_id: &str) -> Result<(String, u64), String> {
        self.jobs
            .get(run_id)
            .map_err(|_| "workflow store unavailable".to_owned())?
            .and_then(|job| job.metadata)
            .and_then(|metadata| {
                let workflow = metadata["workflow"].as_str()?.to_owned();
                let revision = metadata["definition_revision"].as_u64().unwrap_or(0);
                Some((workflow, revision))
            })
            .ok_or_else(|| "workflow run has no definition identity".to_owned())
    }

    pub(super) fn execute_state(&self, run_id: &str, call: &PendingCall) -> Result<Value, String> {
        let (workflow, definition_revision) = self.workflow_identity_for_run(run_id)?;
        let key = || {
            call.args["key"]
                .as_str()
                .ok_or_else(|| "workflow state key is required".to_owned())
        };
        match call.kind.as_str() {
            "state.get" => self
                .workflows
                .state_value(&workflow, key()?, definition_revision)
                .map(|value| value.unwrap_or(Value::Null))
                .map_err(|_| "workflow state unavailable".to_owned()),
            "state.list" => self
                .workflows
                .list_state_for_revision(&workflow, Some(definition_revision))
                .and_then(|state| serde_json::to_value(state).map_err(invalid_data))
                .map_err(|_| "workflow state unavailable".to_owned()),
            "state.set" => {
                let value = call.args.get("value").cloned().unwrap_or(Value::Null);
                let secret = call.args["secret"].as_bool().unwrap_or(false);
                let metadata = call
                    .args
                    .get("metadata")
                    .cloned()
                    .filter(|value| !value.is_null());
                if key()?.starts_with("__http_cookie/") || metadata.as_ref().is_some_and(|value| value.get("httpOrigin").is_some()) {
                    return Err("HTTP grants are managed outside workflow code".into());
                }
                let revision = match call.args.get("expectedRevision") {
                    None | Some(Value::Null) => None,
                    Some(value) => Some(value.as_u64().ok_or_else(|| "expectedRevision must be a non-negative integer".to_owned())?),
                };
                self.workflows
                    .set_state_for_revision(
                        &workflow,
                        key()?,
                        value,
                        secret,
                        metadata,
                        revision,
                        Some(run_id),
                        &format!("{run_id}:{}", call.key),
                        Some(definition_revision),
                        true,
                    )
                    .and_then(|state| serde_json::to_value(state).map_err(invalid_data))
                    .map_err(|error| error.to_string())
            }
            "state.delete" => {
                let revision = call.args["revision"]
                    .as_u64()
                    .ok_or_else(|| "workflow state revision is required".to_owned())?;
                self.workflows
                    .delete_state_for_revision(&workflow, key()?, revision, Some(&format!("{run_id}:{}", call.key)), Some(definition_revision))
                    .map(|_| Value::Null)
                    .map_err(|error| error.to_string())
            }
            _ => Err("unsupported workflow state call".into()),
        }
    }

    pub(super) fn resolve_secret_ref(&self, (workflow, revision): &(String, u64), origin: &str, secret_ref: &str) -> Result<String, String> {
        self.workflows
            .resolve_secret(workflow, origin, secret_ref, *revision)
            .map_err(|_| "workflow secret store is unavailable".to_owned())?
            .ok_or_else(|| "workflow secret reference is unavailable".to_owned())
    }

    pub(super) fn project_http_response(
        &self,
        run_id: &str,
        call_key: &str,
        capture_origin: Option<&str>,
        response: RawHttpResponse,
    ) -> Result<Value, String> {
        let workflow = self.workflow_for_run(run_id)?;
        let mut secrets = response.secrets;
        secrets.extend(response.cookies.iter().map(|(_, value)| value.clone()).filter(|value| !value.is_empty()));
        let redact = response_redactor(&secrets);
        let parsed = serde_json::from_str::<Value>(&response.text).ok().map(|value| redact_json(value, &redact));
        let text = parsed.as_ref().map(Value::to_string).unwrap_or_else(|| redact(response.text));
        let mut headers = serde_json::Map::new();
        for (name, values) in response.headers {
            let values = if sensitive_header(&name) {
                vec!["[REDACTED]".to_owned()]
            } else {
                values
                    .into_iter()
                    .map(&redact)
                    .collect()
            };
            headers.insert(name, json!(values));
        }
        let cookies: Vec<_> = if let Some(origin) = capture_origin {
            let revision = self.jobs.get(run_id).map_err(|_| "workflow run store unavailable".to_owned())?
                .and_then(|job| job.metadata)
                .and_then(|metadata| metadata["definition_revision"].as_u64());
            let eligible: Vec<_> = response.cookies.into_iter().enumerate().filter(|(_, (name, value))| {
                name.len() <= 256 && !value.is_empty() && value.len() <= 4096
            }).take(8).collect();
            (0..3).find_map(|_| self.workflows.capture_cookies(&workflow, run_id, call_key, origin, revision, eligible.clone()).ok()).ok_or(())
                .map_err(|_| "workflow cookie store unavailable".to_owned())?
                .into_iter().map(|(name, secret_ref)| json!({"name":redact(name),"value":{"secretRef":secret_ref}}))
                .collect()
        } else {
            Vec::new()
        };
        Ok(json!({
            "status":response.status,
            "headers":headers,
            "cookies":cookies,
            "text":text,
            "json":parsed,
        }))
    }

    pub(super) async fn deliver_value(
        &self,
        host: &WorkflowHost,
        session_ref: &str,
        message: &str,
        key: &str,
    ) -> Result<Value, String> {
        let request = catalog::Request::Deliver(catalog::Deliver::Session {
            settings: None,
            session_ref: session_ref.to_owned(),
            message: message.to_owned(),
            attachments: None,
            mode: catalog::DeliveryMode::Start,
            request_key: key.to_owned(),
            sender: None,
            expected_turn: None,
        });
        let channel = crate::application::claude_web_parent::cloud_channel(session_ref).is_some();
        let port = FLEET.get().filter(|_| channel).unwrap_or(&host.deliver);
        let result = port
            .call(&host.identity, request)
            .await
            .ok_or_else(|| "workflow delivery is unavailable".to_owned())?;
        if result.is_error == Some(true) {
            return Err(result
                .structured_content
                .map(|value| value.to_string())
                .unwrap_or_else(|| "workflow delivery failed".into()));
        }
        let content = result.structured_content.unwrap_or(Value::Null);
        if channel && content["outcome"] != "delivered" {
            return Err(content.to_string());
        }
        Ok(content)
    }
}

/// Pure: why herder() refuses a write, or `None` for a letter with a usable nonce.
fn write_refusal(tool: &str, nonce: Option<&Value>) -> Option<String> {
    let nonce = nonce.and_then(Value::as_str).filter(|nonce| !nonce.trim().is_empty());
    match nonce {
        Some(nonce) if tool == "mailbox_post" && nonce.len() > 128 => Some(format!(
            "herder() refused mailbox_post: its nonce has {} bytes, at most 128 are allowed", nonce.len()
        )),
        Some(_) if tool == "mailbox_post" => None,
        _ => Some(format!("herder() only reads except goal_set, mailbox_join and mailbox_post with a nonce: refused {tool}")),
    }
}

#[cfg(test)]
mod write_refusal_tests {
    use super::*;

    #[test]
    fn a_too_long_nonce_is_called_too_long_not_missing() {
        let long = Value::String("n".repeat(129));
        let said = write_refusal("mailbox_post", Some(&long)).unwrap();
        assert!(said.contains("129 bytes") && said.contains("at most 128"), "{said}");
        assert_eq!(write_refusal("mailbox_post", Some(&Value::String("n".repeat(128)))), None);
        let missing = write_refusal("mailbox_post", None).unwrap();
        assert!(missing.contains("with a nonce: refused mailbox_post"), "{missing}");
        assert!(write_refusal("goal_list", Some(&long)).unwrap().ends_with("refused goal_list"));
    }
}
