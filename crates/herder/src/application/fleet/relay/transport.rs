use super::*;

pub struct Relay {
    pub(super) client: Client,
    pub(super) endpoint: Url,
    pub(super) has_authorization: bool,
    pub(super) initialized: Mutex<Option<Option<HeaderValue>>>,
    pub(super) instruction_context: Mutex<Option<String>>,
    pub(super) next: AtomicU64,
}
impl Relay {
    pub(super) async fn managed_rpc(
        &self,
        descriptor: &ManagedDescriptor,
        method: &str,
        mut params: Value,
        name: Option<&str>,
    ) -> Result<Value, &'static str> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28", "io.modelcontextprotocol/clientInfo":{"name":"agent-herder-fleet","version":env!("CARGO_PKG_VERSION")}, "io.modelcontextprotocol/clientCapabilities":{}});
        let mut request = self
            .client
            .post(descriptor.endpoint.clone())
            .header(ACCEPT, "application/json, text/event-stream")
            .header("Mcp-Protocol-Version", "2026-07-28")
            .header("Mcp-Method", method)
            .header("Gptadmin-Connection-Binding", descriptor.binding.clone());
        if let Some(name) = name {
            request = request.header("Mcp-Name", name);
        }
        let work = async {
            let mut response = request
                .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
                .send()
                .await
                .map_err(|_| "gptadmin_unavailable")?;
            if !response.status().is_success() {
                return Err(match response.status().as_u16() {
                    401 | 403 => "gptadmin_unauthorized",
                    404 | 405 | 501 => "gptadmin_unsupported",
                    _ => "gptadmin_unavailable",
                });
            }
            let sse = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(is_event_stream);
            let envelope: Value = if sse {
                let mut body = SseBody::new(response, 1024 * 1024);
                loop {
                    let frame = body.next_frame().await?;
                    if frame["id"] == id {
                        break frame;
                    }
                }
            } else {
                let mut bytes = Vec::new();
                while let Some(chunk) =
                    response.chunk().await.map_err(|_| "gptadmin_unavailable")?
                {
                    if bytes.len() + chunk.len() > 1024 * 1024 {
                        return Err("gptadmin_response_limit");
                    }
                    bytes.extend_from_slice(&chunk);
                }
                serde_json::from_slice(&bytes).map_err(|_| "gptadmin_invalid_response")?
            };
            if envelope["id"] != id || envelope["jsonrpc"] != "2.0" {
                return Err("gptadmin_invalid_response");
            }
            if envelope.get("error").is_some() {
                return Err(if envelope["error"]["code"] == -32601 {
                    "gptadmin_unsupported"
                } else {
                    "gptadmin_rpc_failed"
                });
            }
            envelope
                .get("result")
                .cloned()
                .ok_or("gptadmin_invalid_response")
        };
        tokio::time::timeout(Duration::from_secs(30), work)
            .await
            .map_err(|_| "gptadmin_deadline")?
    }

    pub(super) async fn managed_resource_call(
        &self,
        target: &str,
        method: &str,
        params: Value,
        name: Option<&str>,
    ) -> Result<Value, &'static str> {
        let descriptor = self.managed_descriptor(target).await?;
        self.managed_rpc(&descriptor, method, params, name).await
    }

    pub async fn resources_list(
        &self,
        target: &str,
        cursor: Option<&str>,
    ) -> Result<Value, &'static str> {
        let mut params = json!({});
        if let Some(cursor) = cursor {
            params["cursor"] = json!(cursor);
        }
        self.managed_resource_call(target, "resources/list", params, None)
            .await
    }

    pub async fn resources_templates_list(
        &self,
        target: &str,
        cursor: Option<&str>,
    ) -> Result<Value, &'static str> {
        let mut params = json!({});
        if let Some(cursor) = cursor {
            params["cursor"] = json!(cursor);
        }
        self.managed_resource_call(target, "resources/templates/list", params, None)
            .await
    }
    #[allow(dead_code)]
    pub(super) async fn managed_descriptor(
        &self,
        target: &str,
    ) -> Result<ManagedDescriptor, &'static str> {
        if !self.has_authorization {
            return Err("gptadmin_unauthorized");
        }
        let parts: Vec<_> = target.split(':').collect();
        if parts.len() != 4
            || parts[0] != "mcp"
            || parts[1] != "shell"
            || parts[2..].iter().any(|part| {
                part.is_empty() || part.chars().any(|c| c.is_control() || c.is_whitespace())
            })
        {
            return Err("gptadmin_invalid_target");
        }
        let discovered = self
            .facade("discover", json!({"query":target,"detail":"full"}))
            .await?;
        validate_managed_descriptor(&self.endpoint, target, &discovered)
    }

    #[allow(dead_code)]
    pub(super) async fn managed_listen(
        &self,
        descriptor: &ManagedDescriptor,
        uri: &str,
    ) -> Result<ManagedStream, &'static str> {
        if uri.trim().is_empty() {
            return Err("gptadmin_denied_uri");
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let response = self.client.post(descriptor.endpoint.clone())
            .header(ACCEPT, "application/json, text/event-stream")
            .header("Mcp-Protocol-Version", "2026-07-28")
            .header("Mcp-Method", "subscriptions/listen")
            .header("Gptadmin-Connection-Binding", descriptor.binding.clone())
            .json(&json!({"jsonrpc":"2.0","id":id,"method":"subscriptions/listen","params":{
                "notifications":{"resourceSubscriptions":[uri]},
                "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28", "io.modelcontextprotocol/clientInfo":{"name":"agent-herder-fleet","version":env!("CARGO_PKG_VERSION")}, "io.modelcontextprotocol/clientCapabilities":{}}
            }})).send().await.map_err(|_| "gptadmin_unavailable")?;
        if !response.status().is_success() {
            return Err(match response.status().as_u16() {
                401 | 403 => "gptadmin_unauthorized",
                404 | 405 | 501 => "gptadmin_unsupported",
                _ => "gptadmin_unavailable",
            });
        }
        if !response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(is_event_stream)
        {
            return Err("gptadmin_unsupported");
        }
        let mut stream = ManagedStream {
            body: SseBody::new(response, 65536),
            id,
            uri: uri.to_owned(),
        };
        let ack = stream.body.next_frame().await?;
        if ack["jsonrpc"] != "2.0"
            || ack["method"] != "notifications/subscriptions/acknowledged"
            || ack.pointer("/params/_meta/io.modelcontextprotocol~1subscriptionId")
                != Some(&json!(id))
        {
            return Err("gptadmin_stream_protocol");
        }
        if ack.pointer("/params/notifications/resourceSubscriptions") != Some(&json!([uri])) {
            return Err("gptadmin_denied_uri");
        }
        Ok(stream)
    }

    pub fn new(endpoint: Url, headers: HeaderMap) -> Result<Self, &'static str> {
        let has_authorization = headers.contains_key(reqwest::header::AUTHORIZATION);
        let client = Client::builder()
            .redirect(Policy::none())
            .default_headers(headers)
            .build()
            .map_err(|_| "fleet_registry_invalid")?;
        Ok(Self {
            client,
            endpoint,
            has_authorization,
            initialized: Mutex::new(None),
            instruction_context: Mutex::new(None),
            next: AtomicU64::new(1),
        })
    }

    pub(super) async fn rpc(
        &self,
        method: &str,
        params: Value,
        session: Option<&HeaderValue>,
    ) -> Result<(Value, Option<HeaderValue>), &'static str> {
        self.rpc_observed(method, params, session, None).await
    }

    pub(super) async fn rpc_observed(
        &self,
        method: &str,
        params: Value,
        session: Option<&HeaderValue>,
        exec_rejected: Option<&mut bool>,
    ) -> Result<(Value, Option<HeaderValue>), &'static str> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let notification = method.starts_with("notifications/");
        let mut frame = json!({"jsonrpc":"2.0","method":method,"params":params});
        if !notification {
            frame["id"] = id.into();
        }
        let mut req = self
            .client
            .post(self.endpoint.clone())
            .header(ACCEPT, "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-11-25");
        if let Some(session) = session {
            req = req.header("Mcp-Session-Id", session);
        }
        let mut res = req
            .json(&frame)
            .send()
            .await
            .map_err(|_| "gptadmin_unavailable")?;
        if !res.status().is_success() {
            return Err(match res.status().as_u16() {
                401 | 403 => "gptadmin_unauthorized",
                _ => "gptadmin_unavailable",
            });
        }
        let sid = res.headers().get("Mcp-Session-Id").cloned();
        if notification {
            return Ok((Value::Null, sid));
        }
        let sse = res
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("text/event-stream"));
        let mut buffer = Vec::new();
        let mut consumed = 0;
        let envelope = loop {
            let chunk = res.chunk().await.map_err(|_| "gptadmin_unavailable")?;
            if let Some(bytes) = chunk {
                consumed += bytes.len();
                if consumed > 1024 * 1024 {
                    return Err("gptadmin_response_limit");
                }
                buffer.extend_from_slice(&bytes);
                if sse {
                    let mut result = None;
                    while let Some((at, len)) = (0..buffer.len()).find_map(|i| {
                        let tail = &buffer[i..];
                        if tail.starts_with(b"\n\n") {
                            Some((i, 2))
                        } else if tail.starts_with(b"\r\n\r\n") {
                            Some((i, 4))
                        } else {
                            None
                        }
                    }) {
                        let event = String::from_utf8_lossy(&buffer[..at])
                            .lines()
                            .filter_map(|l| l.strip_prefix("data:"))
                            .map(str::trim_start)
                            .collect::<Vec<_>>()
                            .join("\n");
                        buffer.drain(..at + len);
                        if let Ok(frame) = serde_json::from_str::<Value>(&event)
                            && frame["id"] == id
                        {
                            result = Some(frame);
                            break;
                        }
                    }
                    if let Some(frame) = result {
                        break frame;
                    }
                }
            } else {
                if sse {
                    return Err("gptadmin_missing_response");
                }
                break serde_json::from_slice::<Value>(&buffer)
                    .map_err(|_| "gptadmin_invalid_response")?;
            }
        };
        if let Some(rejected) = exec_rejected {
            *rejected = confirms_exec_rejection(&frame, &envelope);
        }
        if super::super::is_unknown_tool_response(&envelope) {
            return Err(super::super::LEGACY_TOOL_REQUIRED);
        }
        if envelope["id"] != id || envelope.get("error").is_some() {
            return Err("gptadmin_rpc_failed");
        }
        Ok((
            envelope
                .get("result")
                .cloned()
                .ok_or("gptadmin_invalid_response")?,
            sid,
        ))
    }

    pub(super) async fn facade(&self, tool: &str, args: Value) -> Result<Value, &'static str> {
        self.facade_observed(tool, args, None).await
    }

    pub(super) async fn facade_observed(
        &self,
        tool: &str,
        args: Value,
        exec_rejected: Option<&mut bool>,
    ) -> Result<Value, &'static str> {
        unwrap(self.facade_reply(tool, args, exec_rejected).await?)
    }

    /// The raw tools/call result, not yet unwrapped.
    pub(super) async fn facade_reply(
        &self,
        tool: &str,
        args: Value,
        exec_rejected: Option<&mut bool>,
    ) -> Result<Value, &'static str> {
        let session = {
            let mut lock = self.initialized.lock().await;
            if lock.is_none() {
                let (_,sid)=self.rpc("initialize",json!({"protocolVersion":"2025-11-25","clientInfo":{"name":"agent-herder-fleet","version":"1"},"capabilities":{}}),None).await?;
                self.rpc("notifications/initialized", json!({}), sid.as_ref())
                    .await?;
                *lock = Some(sid);
            }
            lock.clone().flatten()
        };
        let (result, _) = self
            .rpc_observed(
                "tools/call",
                json!({"name":tool,"arguments":args}),
                session.as_ref(),
                exec_rejected,
            )
            .await?;
        Ok(result)
    }

    pub(super) async fn context(&self) -> Result<String, &'static str> {
        let mut context = self.instruction_context.lock().await;
        if let Some(context) = context.as_ref() {
            return Ok(context.clone());
        }
        let schema = self.facade_reply("schema", json!({"target":"hub"}), None).await;
        let value = match context_step_after_schema(&schema) {
            ContextStep::Use(value) => value,
            ContextStep::TrySearch => {
                let search = self
                    .facade_reply("search", json!({"query":"exec"}), None)
                    .await;
                context_from_search(&search)?
            }
        };
        *context = Some(value.clone());
        Ok(value)
    }

    /// target is taken from the protected peer binding. Only the arguments are user data.
    pub async fn call(&self, target: &str, tool: &str, args: Value) -> Result<Value, &'static str> {
        self.call_with_admission(target, tool, args)
            .await
            .map_err(RelayCallFailure::code)
    }

    pub(crate) async fn call_with_admission(
        &self,
        target: &str,
        tool: &str,
        args: Value,
    ) -> Result<Value, RelayCallFailure> {
        let code = format!("return await mcp.call({},{},{});", json!(target), json!(tool), args);
        self.exec_code(code).await
    }

    /// Runs herder's own `code` in the hub's exec and waits up to 30 s for its job; never a user's text.
    pub(crate) async fn exec_code(&self, code: String) -> Result<Value, RelayCallFailure> {
        let mut submitted = false;
        let mut exec_rejected = false;
        let work = async {
            let context = self.context().await?;
            // A lost response or failed job poll cannot prove absence. Only an
            // exact rejection of this exec RPC can clear possible admission.
            submitted = true;
            let mut row = self
                .facade_observed(
                    "exec",
                    exec_arguments(code, context),
                    Some(&mut exec_rejected),
                )
                .await?;
            while matches!(
                row["status"].as_str(),
                Some("queued" | "running" | "pending" | "waiting")
            ) {
                let id = row["job_id"]
                    .as_str()
                    .or(row["id"].as_str())
                    .ok_or("gptadmin_job_identity_missing")?;
                let mut args = json!({"id":id,"detail":"full"});
                if let Some(owner) = row["owner_target"].as_str() {
                    args["owner_target"] = json!(owner);
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
                row = self.facade("job", args).await?;
            }
            Ok(row)
        };
        let outcome = tokio::time::timeout(Duration::from_secs(30), work)
            .await
            .unwrap_or(Err("gptadmin_deadline"));
        outcome.map_err(|code| relay_call_failure(submitted, exec_rejected, code))
    }
}
