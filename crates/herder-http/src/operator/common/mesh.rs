use super::{Value, digest, json};
use reqwest::{
    Client, Url,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) fn peers(host: &str) -> Vec<String> {
    let mut names: Vec<String> = match std::env::var("AGENT_HERDER_FLEET_PEERS")
        .ok()
        .filter(|s| !s.trim().is_empty())
    {
        Some(raw) => serde_json::from_str::<Vec<Value>>(&raw)
            .ok()
            .and_then(|rows| {
                rows.iter()
                    .map(|p| {
                        p["sshHost"].as_str()?;
                        p["port"].as_u64()?;
                        p["nativeUser"].as_str()?;
                        Some(p["hostId"].as_str()?.trim().to_owned())
                    })
                    .collect()
            })
            .unwrap_or_default(),
        None => [
            "roomhacker-server-100",
            "server-44",
            "roomhacker-server-88",
            "mac-mini-2012.lan",
        ]
        .map(str::to_owned)
        .to_vec(),
    };
    names.retain(|s| !s.is_empty() && s != host && s != "MacBook-Pro-User.local");
    names.sort();
    names.dedup();
    names
}
// The credential pin covers JSON.stringify([url, headers]), including the
// original header order. HeaderMap and serde_json::Map cannot preserve that contract.
#[derive(serde::Deserialize)]
struct Config {
    mcp: Servers,
}
#[derive(serde::Deserialize)]
struct Servers {
    servers: Bindings,
}
#[derive(serde::Deserialize)]
struct Bindings {
    gptadmin: Binding,
}
#[derive(serde::Deserialize)]
struct Binding {
    enabled: Option<bool>,
    url: String,
    #[serde(deserialize_with = "ordered_headers")]
    headers: Vec<(String, String)>,
}
fn ordered_headers<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<(String, String)>, D::Error> {
    struct Visitor;
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = Vec<(String, String)>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("HTTP headers")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut pairs = vec![];
            while let Some(pair) = map.next_entry()? {
                pairs.push(pair)
            }
            Ok(pairs)
        }
    }
    d.deserialize_map(Visitor)
}
pub(super) struct Mesh {
    client: Client,
    url: Url,
    headers: HeaderMap,
}
impl Mesh {
    pub(super) fn load(home: &Path) -> Option<Self> {
        let pin = std::env::var("AGENT_HERDER_FLEET_CREDENTIAL_PIN").ok()?;
        let path = std::env::var_os("AGENT_HERDER_FLEET_MESH_CONFIG")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".zcode/cli/config.json"));
        let bytes = std::fs::read(path).ok()?;
        if bytes.len() > 262144 {
            return None;
        }
        let server = serde_json::from_slice::<Config>(&bytes)
            .ok()?
            .mcp
            .servers
            .gptadmin;
        if server.enabled == Some(false) {
            return None;
        }
        let url = Url::parse(&server.url).ok()?;
        if url.scheme() != "https"
            || !url.host_str()?.ends_with(".gptadmin.bezrabotnyi.com")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || url.query().is_some()
        {
            return None;
        }
        let pairs: Vec<_> = server
            .headers
            .iter()
            .map(|(k, v)| format!("{}:{}", json!(k), json!(v)))
            .collect();
        let material = format!("[{},{{{}}}]", json!(url.as_str()), pairs.join(","));
        if digest(material.as_bytes()) != pin {
            return None;
        }
        let mut headers = HeaderMap::new();
        for (k, v) in server.headers {
            if v.len() > 8192 {
                return None;
            }
            headers.insert(
                HeaderName::from_bytes(k.as_bytes()).ok()?,
                HeaderValue::from_str(&v).ok()?,
            );
        }
        if !headers.contains_key("authorization") {
            return None;
        }
        Some(Self {
            client: Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(4))
                .build()
                .ok()?,
            url,
            headers,
        })
    }
    async fn rpc(
        &self,
        session: &mut Option<HeaderValue>,
        method: &str,
        params: Value,
        id: u64,
    ) -> Option<Value> {
        let mut req = self
            .client
            .post(self.url.clone())
            .headers(self.headers.clone())
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-11-25");
        if let Some(s) = session.as_ref() {
            req = req.header("mcp-session-id", s)
        }
        let mut body = json!({"jsonrpc":"2.0","method":method,"params":params});
        if id != 0 {
            body["id"] = json!(id)
        }
        let mut response = req.json(&body).send().await.ok()?.error_for_status().ok()?;
        if method == "initialize" {
            *session = response.headers().get("mcp-session-id").cloned()
        }
        if id == 0 {
            return Some(Value::Null);
        }
        let mut buf = vec![];
        while let Some(chunk) = response.chunk().await.ok()? {
            if buf.len() + chunk.len() > 1048576 {
                return None;
            }
            buf.extend_from_slice(&chunk);
            if let Ok(s) = std::str::from_utf8(&buf) {
                for line in s.lines().filter_map(|l| l.strip_prefix("data:")) {
                    if let Ok(v) = serde_json::from_str::<Value>(line)
                        && v["id"] == id
                    {
                        return v.get("result").cloned();
                    }
                }
            }
        }
        let v: Value = serde_json::from_slice(&buf).ok()?;
        if v["id"] != id {
            return None;
        }
        v.get("result").cloned()
    }
}
fn unwrap(mut v: Value) -> Option<Value> {
    for _ in 0..8 {
        if v["isError"] == true || v["status"] == "failed" {
            return None;
        }
        if let Some(inner) = ["structuredContent", "result", "response"]
            .iter()
            .find_map(|k| v.get(*k).filter(|s| s.is_object()))
        {
            v = inner.clone()
        } else if let Some(t) = v.pointer("/content/0/text").and_then(Value::as_str) {
            v = serde_json::from_str(t).ok()?
        } else {
            return Some(v);
        }
    }
    None
}
/// meshd first, by the node's roster key; the GPT Admin hub stays only as the
/// explicit fallback, taken with a warning (fail open).
pub(super) async fn call(
    mesh: &Option<Mesh>,
    host: &str,
    tool: &str,
    args: Value,
) -> Option<Value> {
    let client = herder::application::fleet::meshd::MeshdClient::from_env();
    let hub = mesh.as_ref().map(|_| "GPT Admin hub");
    let hub_args = args.clone();
    herder::application::fleet::meshd::route(client.as_ref(), host, tool, &args, hub, || async move {
        hub_call(mesh, host, tool, hub_args).await.ok_or("fleet_owner_unavailable")
    })
    .await
    .ok()
}

async fn hub_call(
    mesh: &Option<Mesh>,
    host: &str,
    tool: &str,
    args: Value,
) -> Option<Value> {
    let mesh = mesh.as_ref()?;
    let mut session = None;
    mesh.rpc(&mut session,"initialize",json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"herder-settings","version":"1"}}),1).await?;
    mesh.rpc(&mut session, "notifications/initialized", json!({}), 0)
        .await?;
    let node = if host == "mac-mini-2012.lan" {
        "mac-mini-node"
    } else {
        host
    };
    let target = json!(format!("mcp:shell:{node}:HerderFleet"));
    let code = format!("return await mcp.call({target},{},{args});", json!(tool));
    let mut result=unwrap(mesh.rpc(&mut session,"tools/call",json!({"name":"exec","arguments":{"code":code,"timeout_ms":3500,"max_output_bytes":65536}}),2).await?)?;
    for id in 3..10 {
        if !matches!(
            result["status"].as_str(),
            Some("queued" | "running" | "waiting" | "pending")
        ) {
            return Some(result);
        }
        let mut args =
            json!({"id":result["job_id"].as_str().or(result["id"].as_str())?,"detail":"full"});
        if result["owner_target"].is_string() {
            args["owner_target"] = result["owner_target"].clone()
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        result = unwrap(
            mesh.rpc(
                &mut session,
                "tools/call",
                json!({"name":"job","arguments":args}),
                id,
            )
            .await?,
        )?;
    }
    None
}
pub(super) async fn status(
    mesh: &Option<Mesh>,
    host: &str,
    tool: &str,
    args: Value,
) -> Option<Value> {
    let mut s = call(mesh, host, tool, args).await?;
    if s["ok"] != true || s["hostId"] != host {
        return None;
    }
    // Notice and restore return an apply receipt. Read back the node's
    // actual consent and revision without repeating the mutation.
    if !s["optIn"].is_boolean()
        && matches!(tool, "common_settings_notice" | "common_settings_restore")
    {
        s = call(mesh, host, "common_settings_status", json!({})).await?;
    }
    (s["ok"] == true && s["hostId"] == host && s["optIn"].is_boolean()).then_some(s)
}
