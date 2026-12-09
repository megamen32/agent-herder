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

pub struct Relay {
    client: Client,
    endpoint: Url,
    initialized: Mutex<Option<Option<HeaderValue>>>,
    instruction_context: Mutex<Option<String>>,
    next: AtomicU64,
}
impl Relay {
    pub fn new(endpoint: Url, headers: HeaderMap) -> Result<Self, &'static str> {
        let client = Client::builder()
            .redirect(Policy::none())
            .default_headers(headers)
            .build()
            .map_err(|_| "fleet_registry_invalid")?;
        Ok(Self {
            client,
            endpoint,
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
