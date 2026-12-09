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

// Not connected to the engine until the managed GPTAdmin route is deployed and proven.
#[allow(dead_code)]
struct ManagedDescriptor {
    endpoint: Url,
    binding: HeaderValue,
}

#[allow(dead_code)]
struct ManagedStream {
    response: reqwest::Response,
    buffer: Vec<u8>,
    id: u64,
    uri: String,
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
impl ManagedStream {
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
            if self.buffer.len() + chunk.len() > 65536 {
                return Err("gptadmin_stream_limit");
            }
            self.buffer.extend_from_slice(&chunk);
        }
    }

    async fn next_update(&mut self) -> Result<String, &'static str> {
        let frame = self.next_frame().await?;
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
            .is_some_and(|v| v.split(';').next() == Some("text/event-stream"))
        {
            return Err("gptadmin_unsupported");
        }
        let mut stream = ManagedStream {
            response,
            buffer: Vec::new(),
            id,
            uri: uri.to_owned(),
        };
        let ack = stream.next_frame().await?;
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
            .rpc(
                "tools/call",
                json!({"name":tool,"arguments":args}),
                session.as_ref(),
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
        let work = async {
            let code = format!(
                "return await mcp.call({},{},{});",
                json!(target),
                json!(tool),
                args
            );
            let context = self.context().await?;
            let mut row = self.facade("exec", exec_arguments(code, context)).await?;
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
        tokio::time::timeout(Duration::from_secs(30), work)
            .await
            .map_err(|_| "gptadmin_deadline")?
    }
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
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };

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
