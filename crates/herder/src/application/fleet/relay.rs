//! Existing tenant GPTAdmin MCP transport. A job receipt is polled at its original owner.
use reqwest::{
    Client, Url,
    header::{ACCEPT, HeaderMap, HeaderValue},
    redirect::Policy,
};
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use tokio::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RelayCallFailure {
    BeforeAdmission(&'static str),
    OutcomeUnknown(&'static str),
}

impl RelayCallFailure {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::BeforeAdmission(code) | Self::OutcomeUnknown(code) => code,
        }
    }
}

fn relay_call_failure(submitted: bool, exec_rejected: bool, code: &'static str) -> RelayCallFailure {
    if submitted && !exec_rejected {
        RelayCallFailure::OutcomeUnknown(code)
    } else {
        RelayCallFailure::BeforeAdmission(code)
    }
}

fn confirms_exec_rejection(request: &Value, response: &Value) -> bool {
    request["jsonrpc"] == "2.0"
        && request["method"] == "tools/call"
        && request.pointer("/params/name").and_then(Value::as_str) == Some("exec")
        && request["id"].as_u64().is_some()
        && response["jsonrpc"] == "2.0"
        && response["id"] == request["id"]
        && response.get("result").is_none()
        && response.pointer("/error/code").and_then(Value::as_i64) == Some(-32601)
        && response.pointer("/error/message").and_then(Value::as_str).is_some()
}


// Not connected to the engine until the managed GPTAdmin route is deployed and proven.
#[allow(dead_code)]
struct ManagedDescriptor {
    endpoint: Url,
    binding: HeaderValue,
}

#[allow(dead_code)]
struct ManagedStream {
    body: SseBody,
    id: u64,
    uri: String,
}

struct SseBody {
    response: reqwest::Response,
    buffer: Vec<u8>,
    limit: usize,
}

#[allow(dead_code)]
fn validate_managed_descriptor(
    origin: &Url,
    target: &str,
    discovered: &Value,
) -> Result<ManagedDescriptor, &'static str> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    if origin.scheme() != "https"
        && !(cfg!(test) && origin.scheme() == "http" && origin.host_str() == Some("127.0.0.1"))
    {
        return Err("gptadmin_invalid_discovery");
    }
    let parts: Vec<_> = target.split(':').collect();
    if parts.len() != 4
        || parts[0] != "mcp"
        || parts[1] != "shell"
        || parts[2].is_empty()
        || parts[3].is_empty()
        || parts[2..]
            .iter()
            .any(|s| s.chars().any(|c| c.is_control() || c.is_whitespace()))
    {
        return Err("gptadmin_invalid_target");
    }
    let rows = discovered
        .get("servers")
        .and_then(Value::as_array)
        .ok_or("gptadmin_invalid_discovery")?;
    if rows.len() != 1 {
        return Err("gptadmin_invalid_discovery");
    }
    let mut matching = rows
        .iter()
        .filter(|row| row["server_id"].as_str() == Some(target));
    let row = matching.next().ok_or("gptadmin_invalid_discovery")?;
    if matching.next().is_some()
        || row
            .pointer("/meta/parent_server_id")
            .and_then(Value::as_str)
            != Some(format!("shell:{}", parts[2]).as_str())
        || row.pointer("/meta/child_ref").and_then(Value::as_str) != Some(parts[3])
    {
        return Err("gptadmin_invalid_discovery");
    }
    let descriptor = &row["managed_connection"];
    let expected = format!("/connection/bound.{}/mcp", URL_SAFE_NO_PAD.encode(target));
    let binding = descriptor["binding_generation"]
        .as_str()
        .ok_or("gptadmin_invalid_discovery")?;
    if descriptor["target"].as_str() != Some(target)
        || descriptor["endpoint"].as_str() != Some(&expected)
        || binding.len() != 64
        || !binding
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("gptadmin_invalid_discovery");
    }
    let endpoint = origin
        .join(&expected)
        .map_err(|_| "gptadmin_invalid_discovery")?;
    if endpoint.origin() != origin.origin() {
        return Err("gptadmin_invalid_discovery");
    }
    let mut binding = HeaderValue::from_str(binding).map_err(|_| "gptadmin_invalid_discovery")?;
    binding.set_sensitive(true);
    Ok(ManagedDescriptor { endpoint, binding })
}

#[allow(dead_code)]
impl SseBody {
    fn new(response: reqwest::Response, limit: usize) -> Self {
        Self {
            response,
            buffer: Vec::new(),
            limit,
        }
    }

    async fn next_frame(&mut self) -> Result<Value, &'static str> {
        loop {
            if let Some((at, len)) = (0..self.buffer.len()).find_map(|i| {
                let tail = &self.buffer[i..];
                if tail.starts_with(b"\n\n") {
                    Some((i, 2))
                } else if tail.starts_with(b"\r\n\r\n") {
                    Some((i, 4))
                } else {
                    None
                }
            }) {
                let event = std::str::from_utf8(&self.buffer[..at])
                    .map_err(|_| "gptadmin_stream_protocol")?;
                let data = event
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:"))
                    .map(|line| line.strip_prefix(' ').unwrap_or(line))
                    .collect::<Vec<_>>()
                    .join("\n");
                self.buffer.drain(..at + len);
                if data.is_empty() {
                    continue;
                }
                return serde_json::from_str(&data).map_err(|_| "gptadmin_stream_protocol");
            }
            let chunk = self
                .response
                .chunk()
                .await
                .map_err(|_| "gptadmin_unavailable")?
                .ok_or("gptadmin_stream_closed")?;
            if self.buffer.len() + chunk.len() > self.limit {
                return Err("gptadmin_stream_limit");
            }
            self.buffer.extend_from_slice(&chunk);
        }
    }
}

impl ManagedStream {
    async fn next_update(&mut self) -> Result<String, &'static str> {
        let frame = self.body.next_frame().await?;
        if frame["jsonrpc"] != "2.0"
            || frame["method"] != "notifications/resources/updated"
            || frame.pointer("/params/_meta/io.modelcontextprotocol~1subscriptionId")
                != Some(&json!(self.id))
            || frame.pointer("/params/uri").and_then(Value::as_str) != Some(&self.uri)
        {
            return Err("gptadmin_stream_gap");
        }
        Ok(self.uri.clone())
    }
}

pub struct Relay {
    client: Client,
    endpoint: Url,
    has_authorization: bool,
    initialized: Mutex<Option<Option<HeaderValue>>>,
    instruction_context: Mutex<Option<String>>,
    next: AtomicU64,
}
impl Relay {
    async fn managed_rpc(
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

    async fn managed_resource_call(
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
    async fn managed_descriptor(&self, target: &str) -> Result<ManagedDescriptor, &'static str> {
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
    async fn managed_listen(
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

    async fn rpc(
        &self,
        method: &str,
        params: Value,
        session: Option<&HeaderValue>,
    ) -> Result<(Value, Option<HeaderValue>), &'static str> {
        self.rpc_observed(method, params, session, None).await
    }

    async fn rpc_observed(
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
        if super::is_unknown_tool_response(&envelope) {
            return Err(super::LEGACY_TOOL_REQUIRED);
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

    async fn facade(&self, tool: &str, args: Value) -> Result<Value, &'static str> {
        self.facade_observed(tool, args, None).await
    }

    async fn facade_observed(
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
        unwrap(result)
    }

    async fn context(&self) -> Result<String, &'static str> {
        let mut context = self.instruction_context.lock().await;
        if let Some(context) = context.as_ref() {
            return Ok(context.clone());
        }
        let instructions = self.facade("search", json!({})).await?;
        let value = instruction_context(&instructions)?;
        *context = Some(value.to_owned());
        Ok(value.to_owned())
    }

    /// target is taken from the protected peer binding. Only the arguments are user data.
    pub async fn call(&self, target: &str, tool: &str, args: Value) -> Result<Value, &'static str> {
        self.call_with_admission(target, tool, args).await.map_err(RelayCallFailure::code)
    }

    pub(crate) async fn call_with_admission(
        &self, target: &str, tool: &str, args: Value,
    ) -> Result<Value, RelayCallFailure> {
        let mut submitted = false;
        let mut exec_rejected = false;
        let work = async {
            let code = format!(
                "return await mcp.call({},{},{});",
                json!(target),
                json!(tool),
                args
            );
            let context = self.context().await?;
            // A lost response or failed job poll cannot prove absence. Only an
            // exact rejection of this exec RPC can clear possible admission.
            submitted = true;
            let mut row = self
                .facade_observed("exec", exec_arguments(code, context), Some(&mut exec_rejected))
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

impl crate::workflows::WorkflowResourceTransport for Relay {
    fn subscribe<'a>(
        &'a self,
        target: &'a str,
        uri: &'a str,
    ) -> crate::workflows::ResourceFuture<'a, crate::workflows::ResourceSubscription<'a>> {
        Box::pin(async move {
            let descriptor = self
                .managed_descriptor(target)
                .await
                .map_err(str::to_owned)?;
            let capabilities = self
                .managed_rpc(&descriptor, "server/discover", json!({}), None)
                .await
                .map_err(str::to_owned)?;
            if !capabilities
                .pointer("/capabilities/resources")
                .is_some_and(Value::is_object)
            {
                return Err("gptadmin_unsupported".to_owned());
            }
            let mut stream = self
                .managed_listen(&descriptor, uri)
                .await
                .map_err(str::to_owned)?;
            let id = stream.id.to_string();
            let descriptor = std::sync::Arc::new(descriptor);
            let (sender, notifications) = tokio::sync::mpsc::unbounded_channel();
            tokio::spawn(async move {
                // shortcut: the engine receiver is unbounded, close after 64 wakes until it supports bounded coalescing.
                for _ in 0..64 {
                    tokio::select! {
                        _ = sender.closed() => break,
                        update = stream.next_update() => {
                            if update.is_err() || sender.send(()).is_err() { break; }
                        }
                    }
                }
            });
            Ok(crate::workflows::ResourceSubscription {
                id,
                accepted_uris: vec![uri.to_owned()],
                notifications,
                read: Box::new(move || {
                    let descriptor = descriptor.clone();
                    Box::pin(async move {
                        let result = self
                            .managed_rpc(
                                &descriptor,
                                "resources/read",
                                json!({"uri":uri}),
                                Some(uri),
                            )
                            .await
                            .map_err(str::to_owned)?;
                        let contents = result["contents"]
                            .as_array()
                            .ok_or("gptadmin_invalid_response")?;
                        if contents
                            .iter()
                            .any(|content| content["uri"].as_str() != Some(uri))
                        {
                            return Err("gptadmin_invalid_response".into());
                        }
                        Ok((!contents.is_empty()).then_some(result))
                    })
                }),
            })
        })
    }
}

fn is_event_stream(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("text/event-stream"))
}

fn instruction_context(value: &Value) -> Result<&str, &'static str> {
    value
        .get("context")
        .and_then(Value::as_str)
        .or_else(|| {
            value
                .pointer("/instructions/context")
                .and_then(Value::as_str)
        })
        .ok_or("gptadmin_instruction_context_missing")
}

fn exec_arguments(code: String, context: String) -> Value {
    json!({"code":code,"timeout_ms":30000,"max_output_bytes":65536,"context":context})
}

fn unwrap(mut value: Value) -> Result<Value, &'static str> {
    for _ in 0..8 {
        if super::is_unknown_tool_response(&value) {
            return Err(super::LEGACY_TOOL_REQUIRED);
        }
        if value["isError"] == true || value["status"] == "failed" {
            return Err("gptadmin_tool_failed");
        }
        if let Some(next) = ["structuredContent", "result", "response"]
            .iter()
            .find_map(|k| value.get(*k).filter(|v| v.is_object()))
        {
            value = next.clone();
            continue;
        }
        if let Some(text) = value.pointer("/content/0/text").and_then(Value::as_str)
            && value["content"].as_array().is_some_and(|v| v.len() == 1)
            && text.trim_start().starts_with('{')
        {
            value = serde_json::from_str(text).map_err(|_| "gptadmin_invalid_response")?;
            continue;
        }
        return Ok(value);
    }
    Err("gptadmin_invalid_response")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::WorkflowResourceTransport;
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };

    #[test]
    fn only_a_matching_exec_error_envelope_proves_rejection() {
        let exec = json!({
            "jsonrpc": "2.0", "id": 41, "method": "tools/call",
            "params": {"name": "exec", "arguments": {"code": "fixture"}}
        });
        let rejected = json!({
            "jsonrpc": "2.0", "id": 41,
            "error": {"code": -32601, "message": "unknown tool exec"}
        });
        let mut job = exec.clone();
        job["params"]["name"] = json!("job");
        let mut initialize = exec.clone();
        initialize["method"] = json!("initialize");
        let mut notification = exec.clone();
        notification.as_object_mut().unwrap().remove("id");
        for (case, request, response, expected) in [
            ("exact exec rejection", exec.clone(), rejected.clone(), true),
            ("job rejection is after possible dispatch", job, rejected.clone(), false),
            ("initialization is a different request", initialize, rejected.clone(), false),
            ("a notification has no response identity", notification, rejected.clone(), false),
            (
                "foreign response id", exec.clone(),
                json!({"jsonrpc":"2.0","id":42,"error":{"code":-32601,"message":"unknown tool exec"}}), false,
            ),
            (
                "string response id", exec.clone(),
                json!({"jsonrpc":"2.0","id":"41","error":{"code":-32601,"message":"unknown tool exec"}}), false,
            ),
            (
                "missing protocol", exec.clone(),
                json!({"id":41,"error":{"code":-32601,"message":"unknown tool exec"}}), false,
            ),
            (
                "different RPC error", exec.clone(),
                json!({"jsonrpc":"2.0","id":41,"error":{"code":-32602,"message":"unknown tool exec"}}), false,
            ),
            (
                "string error code", exec.clone(),
                json!({"jsonrpc":"2.0","id":41,"error":{"code":"-32601","message":"unknown tool exec"}}), false,
            ),
            (
                "incomplete error object", exec.clone(),
                json!({"jsonrpc":"2.0","id":41,"error":{"code":-32601}}), false,
            ),
            (
                "result and error cannot prove rejection", exec.clone(),
                json!({"jsonrpc":"2.0","id":41,"result":null,"error":{"code":-32601,"message":"unknown tool exec"}}), false,
            ),
            (
                "nested result error may follow execution", exec.clone(),
                json!({"jsonrpc":"2.0","id":41,"result":{"error":{"code":-32601,"message":"unknown child tool"}}}), false,
            ),
            (
                "textual legacy code is not admission proof", exec,
                json!({"jsonrpc":"2.0","id":41,"result":{"structuredContent":{"code":"legacy_tool_required","message":"unknown tool"}}}), false,
            ),
        ] {
            assert_eq!(confirms_exec_rejection(&request, &response), expected, "{case}");
        }
    }

    #[test]
    fn relay_failure_requires_exec_rejection_proof_to_clear_submission() {
        use RelayCallFailure::*;
        let legacy = super::super::LEGACY_TOOL_REQUIRED;
        for (submitted, exec_rejected, code, expected) in [
            (false, false, "gptadmin_context_missing", BeforeAdmission("gptadmin_context_missing")),
            (true, false, "gptadmin_unavailable", OutcomeUnknown("gptadmin_unavailable")),
            (true, false, "gptadmin_deadline", OutcomeUnknown("gptadmin_deadline")),
            (true, false, legacy, OutcomeUnknown(legacy)),
            (true, false, "gptadmin_job_identity_missing", OutcomeUnknown("gptadmin_job_identity_missing")),
            (false, true, legacy, BeforeAdmission(legacy)),
            (true, true, legacy, BeforeAdmission(legacy)),
        ] {
            let actual = relay_call_failure(submitted, exec_rejected, code);
            assert_eq!(actual, expected);
            assert_eq!(actual.code(), code);
        }
    }

    #[tokio::test]
    async fn relay_exec_rejection_is_distinct_from_job_nested_error_and_lost_response() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        #[derive(Clone, Copy, Debug)]
        enum Reply {
            Lost,
            Nested,
            Job,
            ForeignId,
            Rejected,
        }

        let fixture = tempfile::TempDir::new().unwrap();
        let legacy = super::super::LEGACY_TOOL_REQUIRED;
        for (index, reply) in [Reply::Lost, Reply::Nested, Reply::Job, Reply::ForeignId, Reply::Rejected]
            .into_iter()
            .enumerate()
        {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let mut server = tokio::spawn(async move {
                let mut requests = Vec::new();
                let count = if matches!(reply, Reply::Job) { 2 } else { 1 };
                for step in 0..count {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut bytes = Vec::new();
                    let mut buffer = [0; 4096];
                    let head = loop {
                        let size = socket.read(&mut buffer).await.unwrap();
                        assert!(size > 0, "fixture request header ended early");
                        bytes.extend_from_slice(&buffer[..size]);
                        if let Some(at) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                            break at + 4;
                        }
                    };
                    let headers = String::from_utf8(bytes[..head].to_vec()).unwrap().to_ascii_lowercase();
                    let length: usize = headers.lines()
                        .find_map(|line| line.strip_prefix("content-length: "))
                        .unwrap().parse().unwrap();
                    while bytes.len() < head + length {
                        let size = socket.read(&mut buffer).await.unwrap();
                        assert!(size > 0, "fixture request body ended early");
                        bytes.extend_from_slice(&buffer[..size]);
                    }
                    let request: Value = serde_json::from_slice(&bytes[head..head + length]).unwrap();
                    assert_eq!(request["method"], "tools/call");
                    let name = if step == 0 { "exec" } else { "job" };
                    assert_eq!(request["params"]["name"], name);
                    let id = request["id"].clone();
                    requests.push(request);
                    if matches!(reply, Reply::Lost) {
                        // The request was fully read, then its response is lost.
                        continue;
                    }
                    let response = match (reply, step) {
                        (Reply::Job, 0) => json!({"jsonrpc":"2.0","id":id,"result":{
                            "structuredContent":{"status":"queued","job_id":"owned-job","owner_target":"shell:receipt-owner"}
                        }}),
                        (Reply::Nested, _) => json!({"jsonrpc":"2.0","id":id,"result":{
                            "error":{"code":-32601,"message":"unknown child tool"}
                        }}),
                        (Reply::ForeignId, _) => json!({"jsonrpc":"2.0","id":99999,
                            "error":{"code":-32601,"message":"unknown tool exec"}}),
                        _ => json!({"jsonrpc":"2.0","id":id,
                            "error":{"code":-32601,"message":"unknown tool"}}),
                    };
                    let body = response.to_string();
                    let wire = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    socket.write_all(wire.as_bytes()).await.unwrap();
                }
                requests
            });
            let mut headers = HeaderMap::new();
            headers.insert(reqwest::header::AUTHORIZATION, HeaderValue::from_static("Bearer fixture-owner"));
            let relay = Relay::new(Url::parse(&format!("http://{address}/mcp")).unwrap(), headers).unwrap();
            // These are cached results of an earlier successful initialization/search.
            *relay.initialized.lock().await = Some(None);
            *relay.instruction_context.lock().await = Some("fixture-context".into());
            let outcome = relay.call_with_admission("mcp:shell:fixture:child", "effect", json!({"fixture":index})).await;
            let observed = tokio::time::timeout(Duration::from_secs(5), &mut server).await;
            if observed.is_err() {
                server.abort();
                let _ = server.await;
                panic!("fixture server did not finish its expected requests");
            }
            let requests = observed.unwrap().unwrap();
            std::fs::write(fixture.path().join(format!("requests-{index}.json")), serde_json::to_vec(&requests).unwrap()).unwrap();
            assert_eq!(requests.iter().filter(|row| row["params"]["name"] == "exec").count(), 1);
            assert_eq!(requests[0]["params"]["arguments"]["context"], "fixture-context");
            if matches!(reply, Reply::Job) {
                assert_eq!(requests[1]["params"]["arguments"], json!({
                    "id":"owned-job","detail":"full","owner_target":"shell:receipt-owner"
                }));
            }
            let expected = match reply {
                Reply::Rejected => RelayCallFailure::BeforeAdmission(legacy),
                Reply::Lost => RelayCallFailure::OutcomeUnknown("gptadmin_unavailable"),
                _ => RelayCallFailure::OutcomeUnknown(legacy),
            };
            assert_eq!(outcome.unwrap_err(), expected, "{reply:?}");
        }
    }


    #[test]
    fn relay_failure_classification_keeps_post_submission_uncertainty() {
        use RelayCallFailure::*;
        for (submitted, code, expected) in [
            (false, "gptadmin_deadline", BeforeAdmission("gptadmin_deadline")),
            (false, "gptadmin_context_missing", BeforeAdmission("gptadmin_context_missing")),
            (true, "gptadmin_deadline", OutcomeUnknown("gptadmin_deadline")),
            (true, "gptadmin_rpc_failed", OutcomeUnknown("gptadmin_rpc_failed")),
            (true, "gptadmin_job_identity_missing", OutcomeUnknown("gptadmin_job_identity_missing")),
        ] {
            let failure = relay_call_failure(submitted, false, code);
            assert_eq!(failure, expected);
            assert_eq!(failure.code(), code);
        }
    }

    #[tokio::test]
    async fn workflow_adapter_and_resource_methods_reject_missing_owner_auth() {
        let relay = Relay::new(
            Url::parse("https://owner.example/mcp").unwrap(),
            HeaderMap::new(),
        )
        .unwrap();
        assert!(
            relay
                .subscribe("mcp:shell:fixture:child", "fixture://inbox")
                .await
                .is_err()
        );
        assert!(
            relay
                .resources_list("mcp:shell:fixture:child", None)
                .await
                .is_err()
        );
        assert!(
            relay
                .resources_templates_list("mcp:shell:fixture:child", None)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn workflow_adapter_exercises_real_http_discovery_list_read_and_wake() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let target = "mcp:shell:fixture:child";
        let path = "/connection/bound.bWNwOnNoZWxsOmZpeHR1cmU6Y2hpbGQ/mcp";
        let binding = "a".repeat(64);
        let server = std::thread::spawn(move || {
            let rotated = "b".repeat(64);
            for step in 0..11 {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut buf = [0; 4096];
                let head = loop {
                    let n = socket.read(&mut buf).unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buf[..n]);
                    if let Some(i) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        break i + 4;
                    }
                };
                let raw = String::from_utf8(bytes[..head].to_vec()).unwrap();
                let headers = raw.to_ascii_lowercase();
                assert!(headers.contains("authorization: bearer fixture-owner\r\n"));
                let len: usize = headers
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                while bytes.len() < head + len {
                    let n = socket.read(&mut buf).unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buf[..n]);
                }
                let request: Value = serde_json::from_slice(&bytes[head..head + len]).unwrap();
                let id = request.get("id").cloned().unwrap_or(Value::Null);
                let method = request["method"].as_str().unwrap();
                let body = if step == 1 {
                    String::new()
                } else if step == 0 {
                    json!({"jsonrpc":"2.0","id":id,"result":{}}).to_string()
                } else if [2, 5, 9].contains(&step) {
                    assert_eq!(request["params"]["name"], "discover");
                    assert_eq!(
                        request["params"]["arguments"],
                        json!({"query":target,"detail":"full"})
                    );
                    let generation = if step == 2 { &binding } else { &rotated };
                    json!({"jsonrpc":"2.0","id":id,"result":{"structuredContent":{"servers":[{"server_id":target,"meta":{"parent_server_id":"shell:fixture","child_ref":"child"},"managed_connection":{"target":target,"endpoint":path,"binding_generation":generation}}]}}}).to_string()
                } else {
                    assert!(raw.starts_with(&format!("POST {path} HTTP/1.1\r\n")));
                    assert!(!raw.lines().next().unwrap().contains(&binding));
                    let generation = if [6, 10].contains(&step) {
                        &rotated
                    } else {
                        &binding
                    };
                    assert!(
                        headers.contains(&format!("gptadmin-connection-binding: {generation}\r\n"))
                    );
                    assert!(headers.contains(&format!("mcp-method: {method}\r\n")));
                    assert!(headers.contains("mcp-protocol-version: 2026-07-28\r\n"));
                    assert_eq!(
                        request["params"]["_meta"]["io.modelcontextprotocol/clientInfo"]["version"],
                        env!("CARGO_PKG_VERSION")
                    );
                    if step == 4 {
                        assert_eq!(method, "subscriptions/listen");
                        format!(
                            "data: {}\n\ndata: {}\n\n",
                            json!({"jsonrpc":"2.0","method":"notifications/subscriptions/acknowledged","params":{"notifications":{"resourceSubscriptions":["fixture://inbox"]},"_meta":{"io.modelcontextprotocol/subscriptionId":id}}}),
                            json!({"jsonrpc":"2.0","method":"notifications/resources/updated","params":{"uri":"fixture://inbox","_meta":{"io.modelcontextprotocol/subscriptionId":id}}})
                        )
                    } else {
                        let result = match step {
                            3 => {
                                assert_eq!(method, "server/discover");
                                json!({"capabilities":{"resources":{}}})
                            }
                            7 | 8 => {
                                assert_eq!(method, "resources/read");
                                assert!(headers.contains("mcp-name: fixture://inbox\r\n"));
                                let uri = if step == 7 {
                                    "fixture://unrelated"
                                } else {
                                    "fixture://inbox"
                                };
                                json!({"contents":[{"uri":uri,"text":"fixture"}]})
                            }
                            6 => {
                                assert_eq!(method, "resources/list");
                                json!({"resources":[{"uri":"fixture://inbox"}]})
                            }
                            10 => {
                                assert_eq!(method, "resources/templates/list");
                                assert_eq!(request["params"]["cursor"], "next");
                                json!({"resourceTemplates":[]})
                            }
                            _ => unreachable!(),
                        };
                        json!({"jsonrpc":"2.0","id":id,"result":result}).to_string()
                    }
                };
                if step == 8 {
                    let frames = format!(
                        "data: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\"}}\n\ndata: {body}\n\n"
                    );
                    write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap();
                    for chunk in frames.as_bytes().chunks(13) {
                        write!(socket, "{:x}\r\n", chunk.len()).unwrap();
                        socket.write_all(chunk).unwrap();
                        socket.write_all(b"\r\n").unwrap();
                    }
                    // Deliberately leave the stream open until the client drops it.
                    assert_eq!(socket.read(&mut buf).unwrap(), 0);
                    continue;
                }
                let content_type = if step == 4 {
                    "text/event-stream"
                } else {
                    "application/json"
                };
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::AUTHORIZATION,
            HeaderValue::from_static("Bearer fixture-owner"),
        );
        let relay = Relay::new(
            Url::parse(&format!("http://{address}/mcp")).unwrap(),
            headers,
        )
        .unwrap();
        let mut subscription = relay.subscribe(target, "fixture://inbox").await.unwrap();
        assert_eq!(subscription.accepted_uris, ["fixture://inbox"]);
        assert_eq!(subscription.notifications.recv().await, Some(()));
        assert_eq!(
            relay.resources_list(target, None).await.unwrap()["resources"][0]["uri"],
            "fixture://inbox"
        );
        assert_eq!(
            (subscription.read)().await.unwrap_err(),
            "gptadmin_invalid_response"
        );
        let result = tokio::time::timeout(Duration::from_secs(2), (subscription.read)())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(result["contents"][0]["text"], "fixture");
        assert_eq!(
            relay
                .resources_templates_list(target, Some("next"))
                .await
                .unwrap()["resourceTemplates"],
            json!([])
        );
        server.join().unwrap();
    }

    #[tokio::test]
    async fn managed_descriptor_and_sse_use_authenticated_header_only_binding() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let target = "mcp:shell:fixture:child";
        let binding = "a".repeat(64);
        let expected_path = "/connection/bound.bWNwOnNoZWxsOmZpeHR1cmU6Y2hpbGQ/mcp";
        let server_binding = binding.clone();
        let server = std::thread::spawn(move || {
            for step in 0..4 {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut buf = [0; 4096];
                let header_end = loop {
                    let n = socket.read(&mut buf).unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buf[..n]);
                    if let Some(i) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        break i + 4;
                    }
                };
                let raw_headers = String::from_utf8(bytes[..header_end].to_vec()).unwrap();
                let headers = raw_headers.to_lowercase();
                assert!(headers.contains("authorization: bearer fixture-owner\r\n"));
                let length: usize = headers
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                while bytes.len() < header_end + length {
                    let n = socket.read(&mut buf).unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buf[..n]);
                }
                let request: Value =
                    serde_json::from_slice(&bytes[header_end..header_end + length]).unwrap();
                let id = request.get("id").cloned().unwrap_or(Value::Null);
                let body = match step {
                    0 => json!({"jsonrpc":"2.0","id":id,"result":{}}).to_string(),
                    1 => String::new(),
                    2 => {
                        assert_eq!(request["params"]["name"], "discover");
                        assert_eq!(
                            request["params"]["arguments"],
                            json!({"query":target,"detail":"full"})
                        );
                        json!({"jsonrpc":"2.0","id":id,"result":{"structuredContent":{"servers":[{"server_id":target,"meta":{"parent_server_id":"shell:fixture","child_ref":"child"},"managed_connection":{"target":target,"endpoint":expected_path,"binding_generation":server_binding}}]}}}).to_string()
                    }
                    _ => {
                        assert!(
                            raw_headers.starts_with(&format!("POST {expected_path} HTTP/1.1\r\n"))
                        );
                        assert!(!headers.lines().next().unwrap().contains(&server_binding));
                        assert!(headers.contains(&format!(
                            "gptadmin-connection-binding: {server_binding}\r\n"
                        )));
                        assert!(headers.contains("mcp-method: subscriptions/listen\r\n"));
                        assert!(headers.contains("mcp-protocol-version: 2026-07-28\r\n"));
                        assert_eq!(
                            request["params"]["_meta"]["io.modelcontextprotocol/clientInfo"]["version"],
                            env!("CARGO_PKG_VERSION")
                        );
                        format!(
                            "data: {}\n\ndata: {}\n\n",
                            json!({"jsonrpc":"2.0","method":"notifications/subscriptions/acknowledged","params":{"notifications":{"resourceSubscriptions":["fixture://inbox"]},"_meta":{"io.modelcontextprotocol/subscriptionId":id}}}),
                            json!({"jsonrpc":"2.0","method":"notifications/resources/updated","params":{"uri":"fixture://inbox","_meta":{"io.modelcontextprotocol/subscriptionId":id}}})
                        )
                    }
                };
                let content_type = if step == 3 {
                    "text/event-stream"
                } else {
                    "application/json"
                };
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::AUTHORIZATION,
            HeaderValue::from_static("Bearer fixture-owner"),
        );
        let relay = Relay::new(
            Url::parse(&format!("http://{address}/mcp")).unwrap(),
            headers,
        )
        .unwrap();
        let descriptor = relay.managed_descriptor(target).await.unwrap();
        let mut stream = relay
            .managed_listen(&descriptor, "fixture://inbox")
            .await
            .unwrap();
        assert_eq!(stream.next_update().await.unwrap(), "fixture://inbox");
        server.join().unwrap();
    }

    #[test]
    fn managed_descriptor_rejects_noncanonical_rows_and_digest_in_path() {
        let target = "mcp:shell:fixture:child";
        let path = "/connection/bound.bWNwOnNoZWxsOmZpeHR1cmU6Y2hpbGQ/mcp";
        let binding = "a".repeat(64);
        let row = json!({"server_id":target,"meta":{"parent_server_id":"shell:fixture","child_ref":"child"},"managed_connection":{"target":target,"endpoint":path,"binding_generation":binding}});
        let origin = Url::parse("https://owner.gptadmin.bezrabotnyi.com/mcp").unwrap();
        assert!(
            validate_managed_descriptor(&origin, target, &json!({"servers":[row.clone()]})).is_ok()
        );
        for bad in [
            format!("{path}?binding={binding}"),
            path.replace("/mcp", &format!(".{binding}/mcp")),
            "https://evil.example/mcp".into(),
            "/server/child/mcp".into(),
        ] {
            let mut altered = row.clone();
            altered["managed_connection"]["endpoint"] = bad.into();
            assert!(
                validate_managed_descriptor(&origin, target, &json!({"servers":[altered]}))
                    .is_err()
            );
        }
        assert!(
            validate_managed_descriptor(&origin, "child", &json!({"servers":[row.clone()]}))
                .is_err()
        );
        assert!(
            validate_managed_descriptor(
                &origin,
                target,
                &json!({"servers":[row.clone(),row.clone()]})
            )
            .is_err()
        );
        assert!(
            validate_managed_descriptor(
                &origin,
                target,
                &json!({"servers":[row.clone(), {"server_id":"mcp:shell:other:child"}]})
            )
            .is_err()
        );
        assert!(
            validate_managed_descriptor(
                &Url::parse("http://owner.example/mcp").unwrap(),
                target,
                &json!({"servers":[row.clone()]})
            )
            .is_err()
        );
        let mut bad = row;
        bad["meta"]["child_ref"] = "other".into();
        assert!(validate_managed_descriptor(&origin, target, &json!({"servers":[bad]})).is_err());
    }

    #[tokio::test]
    async fn managed_discovery_requires_owner_authorization_before_network() {
        let relay = Relay::new(
            Url::parse("https://owner.example/mcp").unwrap(),
            HeaderMap::new(),
        )
        .unwrap();
        assert!(matches!(
            relay.managed_descriptor("mcp:shell:fixture:child").await,
            Err("gptadmin_unauthorized")
        ));
    }

    #[test]
    fn search_context_is_forwarded_to_exec_fixture() {
        let search = json!({
            "instructions": {"context": "Use gptadmin.exec only through the approved MCP seam."}
        });
        let context = instruction_context(&search).unwrap().to_owned();
        let exec = exec_arguments(
            "return await mcp.call(\"shell\",\"exec\",{});".into(),
            context,
        );

        assert_eq!(
            exec["context"],
            "Use gptadmin.exec only through the approved MCP seam."
        );
        assert_eq!(
            exec["code"],
            "return await mcp.call(\"shell\",\"exec\",{});"
        );
    }

    #[test]
    fn missing_search_context_is_rejected() {
        assert_eq!(
            instruction_context(&json!({})),
            Err("gptadmin_instruction_context_missing")
        );
    }
}

/// Retain the configured order: the existing credential pin hashes the exact JS header object.
#[derive(Default)]
struct Headers(Vec<(String, String)>);
impl<'de> serde::Deserialize<'de> for Headers {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Headers;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("header object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Headers, A::Error> {
                let mut headers = Vec::new();
                while let Some(row) = map.next_entry()? {
                    headers.push(row)
                }
                Ok(Headers(headers))
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}
impl serde::Serialize for Headers {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = ser.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            map.serialize_entry(k, v)?
        }
        map.end()
    }
}
impl Relay {
    /// Uses the same ZCode binding and generation pin as the existing Fleet Cabinet.
    pub fn configured() -> Option<Self> {
        #[derive(serde::Deserialize)]
        struct Config {
            mcp: Mcp,
        }
        #[derive(serde::Deserialize)]
        struct Mcp {
            servers: Servers,
        }
        #[derive(serde::Deserialize)]
        struct Servers {
            gptadmin: Entry,
        }
        #[derive(serde::Deserialize)]
        struct Entry {
            url: String,
            headers: Headers,
            enabled: Option<bool>,
        }
        use sha2::{Digest, Sha256};
        use std::{io::Read, path::PathBuf};
        let pin = std::env::var("AGENT_HERDER_FLEET_CREDENTIAL_PIN").ok()?;
        let path = std::env::var_os("AGENT_HERDER_FLEET_MESH_CONFIG")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|home| PathBuf::from(home).join(".zcode/cli/config.json"))
            })?;
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(262145)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > 262144 {
            return None;
        }
        let entry = serde_json::from_slice::<Config>(&bytes)
            .ok()?
            .mcp
            .servers
            .gptadmin;
        let url = Url::parse(&entry.url).ok()?;
        if entry.enabled == Some(false)
            || url.scheme() != "https"
            || !url.host_str()?.ends_with(".gptadmin.bezrabotnyi.com")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        let generation = Sha256::digest(serde_json::to_vec(&(url.as_str(), &entry.headers)).ok()?)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        if generation != pin {
            return None;
        }
        let mut headers = HeaderMap::new();
        for (key, value) in entry.headers.0 {
            if value.len() > 8192 {
                return None;
            }
            let key = reqwest::header::HeaderName::try_from(key).ok()?;
            let mut value = HeaderValue::try_from(value).ok()?;
            value.set_sensitive(true);
            headers.insert(key, value);
        }
        if !headers.contains_key(reqwest::header::AUTHORIZATION) {
            return None;
        }
        Self::new(url, headers).ok()
    }
}
