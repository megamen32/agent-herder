//! Launcher-owned stdio routes. Only compact metadata is requested before selecting an owner.
use rmcp::{
    ClientServiceExt, Peer, RoleClient,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ClientCapabilities, ClientConfig,
        Implementation, ProtocolVersion,
    },
    service::{ClientLifecycleMode, RunningService, ServiceError},
    transport::TokioChildProcess,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};
use tokio::{process::Command, sync::Mutex};

pub type NativeClient = RunningService<RoleClient, ClientConfig>;
pub async fn connect(
    command: Command,
) -> Result<NativeClient, Box<dyn std::error::Error + Send + Sync>> {
    let transport = TokioChildProcess::new(command)?;
    let version = ProtocolVersion::V_2026_07_28;
    let config = ClientConfig::new(
        ClientCapabilities::builder().enable_tasks().build(),
        Implementation::new("herder-compat", env!("CARGO_PKG_VERSION")),
    )
    .with_protocol_version(version.clone());
    let client = config
        .serve_with_lifecycle(
            transport,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![version.clone()],
            },
        )
        .await?;
    if client
        .peer()
        .peer_info()
        .is_none_or(|info| info.protocol_version != version)
    {
        return Err("native endpoint did not negotiate 2026-07-28".into());
    }
    Ok(client)
}
pub struct Mesh {
    routes: BTreeMap<String, Route>,
}
struct Route {
    argv: Vec<String>,
    client: Mutex<Option<NativeClient>>,
}
fn refused(code: &str, host: &str) -> CallToolResponse {
    CallToolResult::structured_error(json!({"code":code,"host":host})).into()
}
impl Route {
    async fn peer(&self) -> Option<Peer<RoleClient>> {
        let mut slot = self.client.lock().await;
        if slot.as_ref().is_none_or(|c| c.is_closed()) {
            let mut command = Command::new(&self.argv[0]);
            command.args(&self.argv[1..]).kill_on_drop(true);
            *slot = tokio::time::timeout(Duration::from_secs(8), connect(command))
                .await
                .ok()?
                .ok();
        }
        slot.as_ref().map(|c| c.peer().clone())
    }
}
impl Mesh {
    pub fn from_json(config: &str) -> Result<Self, &'static str> {
        let specs: BTreeMap<String, Vec<String>> =
            serde_json::from_str(config).map_err(|_| "invalid HERDER_EXPORT_PEERS")?;
        let mut routes = BTreeMap::new();
        for (host, argv) in specs {
            if host.is_empty() || argv.first().is_none_or(String::is_empty) {
                return Err("invalid export peer argv");
            }
            routes.insert(
                host,
                Route {
                    argv,
                    client: Mutex::new(None),
                },
            );
        }
        Ok(Self { routes })
    }
    async fn observe(
        &self,
        local: &Peer<RoleClient>,
        host: &str,
        harness: &str,
        id: &str,
    ) -> Result<Value, String> {
        let peer = match self.routes.get(host) {
            Some(route) => route.peer().await.ok_or("owner_unreachable")?,
            None => {
                let discovered = read(local, "discover_instances", json!({})).await?;
                if !discovered["instances"]
                    .as_array()
                    .ok_or("invalid_owner_response")?
                    .iter()
                    .any(|i| i["node_ref"] == host)
                {
                    return Err("owner_unreachable".into());
                }
                local.clone()
            }
        };
        let resolved = read(
            &peer,
            "session_resolve",
            json!({"node_ref":host,"harness":harness,"native_session_id":id}),
        )
        .await?;
        if resolved["owner"]["node_ref"] != host
            || resolved["owner"]["harness"] != harness
            || resolved["owner"]["native_session_id"] != id
        {
            return Err("owner_profile_mismatch".into());
        }
        let session = resolved["session_ref"]
            .as_str()
            .ok_or("invalid_owner_response")?;
        read(
            &peer,
            "session_watch_snapshot",
            json!({"session_ref":session}),
        )
        .await
    }
    async fn locate(
        &self,
        local: &Peer<RoleClient>,
        id: &str,
        hint: Option<&str>,
    ) -> Result<Option<(String, String, Peer<RoleClient>)>, CallToolResponse> {
        let mut candidates = Vec::new();
        if !hint.is_some_and(|h| self.routes.contains_key(h)) {
            candidates.push((None, local.clone()));
        }
        for (host, route) in &self.routes {
            if hint.is_some_and(|h| h != host) {
                continue;
            }
            let Some(peer) = route.peer().await else {
                return Err(refused("owner_unreachable", host));
            };
            candidates.push((Some(host.as_str()), peer));
        }
        let mut owner = None;
        for (expected, peer) in candidates {
            let host = expected.or(hint).unwrap_or("local");
            let rows = match read(&peer, "discover_instances", json!({})).await {
                Ok(v) => v,
                Err(code) => return Err(refused(&code, host)),
            };
            let Some(instances) = rows["instances"].as_array() else {
                return Err(refused("invalid_owner_response", host));
            };
            let mut scopes = BTreeSet::new();
            for row in instances {
                let (Some(node), Some(harness)) =
                    (row["node_ref"].as_str(), row["harness"].as_str())
                else {
                    return Err(refused("invalid_owner_response", host));
                };
                if expected.is_some_and(|h| h != node) {
                    return Err(refused("owner_profile_mismatch", host));
                }
                if hint.is_none_or(|h| h == node) {
                    scopes.insert((node, harness));
                }
            }
            for (node, harness) in scopes {
                match read(
                    &peer,
                    "session_resolve",
                    json!({"native_session_id":id,"harness":harness,"node_ref":node}),
                )
                .await
                {
                    Ok(v)
                        if v["owner"]["node_ref"] == node
                            && v["owner"]["native_session_id"] == id =>
                    {
                        if owner.is_some() {
                            return Err(refused("ambiguous_native_identity", node));
                        }
                        owner = Some((node.to_owned(), harness.to_owned(), peer.clone()));
                    }
                    Ok(_) => return Err(refused("invalid_owner_response", node)),
                    Err(e) if e == "native_session_not_registered" => {}
                    Err(e) => return Err(refused(&e, node)),
                }
            }
        }
        Ok(owner)
    }
    pub async fn watch(
        &self,
        local: &Peer<RoleClient>,
        request: CallToolRequestParams,
    ) -> Option<CallToolResponse> {
        use herder::{
            application::scoped_stop::watchlist::{PIN_LIMIT, Pin, list_name, report},
            mcp::catalog::{self, Watch},
        };
        let tool = request.name.to_string();
        let args = request.arguments.clone().unwrap_or_default();
        let catalog::Request::Watch(action) = catalog::dispatch(&tool, Value::Object(args.clone()))
            .ok()?
            .request
        else {
            return None;
        };
        let list = match list_name(&action) {
            Ok(name) => name,
            Err(e) => return Some(refused(e, "local")),
        };
        match &action {
            Watch::Pin {
                session_id: Some(id),
                target: None,
                ..
            } => {
                let (host, harness, _) = match self.locate(local, id, None).await {
                    Ok(Some(owner)) => owner,
                    Ok(None) => return Some(refused("session_unavailable", "mesh")),
                    Err(e) => return Some(e),
                };
                let mut args = args.clone();
                args.remove("sessionId");
                args.insert(
                    "target".into(),
                    json!({"hostId":host,"harness":harness,"nativeSessionId":id}),
                );
                let forwarded = CallToolRequestParams::new(tool.clone()).with_arguments(args);
                Some(
                    call_with_legacy(local, forwarded, Duration::from_secs(5))
                        .await
                        .unwrap_or_else(|_| refused("owner_unreachable", "local")),
                )
            }
            Watch::Status {
                stalled_minutes, ..
            } => {
                let minutes = stalled_minutes.unwrap_or(30);
                if !(1..=525600).contains(&minutes) {
                    return Some(refused("invalid_stalled_minutes", "local"));
                }
                let stored = match read(
                    local,
                    "watch_list",
                    json!({"list":list,"scope":args.get("scope")}),
                )
                .await
                {
                    Ok(v) => v,
                    Err(e) => return Some(refused(&e, "local")),
                };
                let Ok(pins) = serde_json::from_value::<Vec<Pin>>(stored["pins"].clone()) else {
                    return Some(refused("invalid_watch_store", "local"));
                };
                let total = pins.len();
                let rows = pins.into_iter().take(PIN_LIMIT).map(|pin| async move {
                    let target = &pin.target;
                    let observation = self
                        .observe(
                            local,
                            &target.host_id,
                            &target.harness,
                            &target.native_session_id,
                        )
                        .await;
                    (
                        pin,
                        herder::application::scoped_stop::watchlist::observation_result(
                            observation,
                        ),
                    )
                });
                let (rows, plans) = tokio::join!(
                    futures_util::future::join_all(rows),
                    read(local, "discover_model_quotas", json!({}))
                );
                let plans = plans.unwrap_or(Value::Null);
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()?
                    .as_millis() as i64;
                let mut status = herder::application::scoped_stop::watchlist::with_plan_summary(
                    report(list, rows, minutes, now),
                    &plans,
                );
                if total > PIN_LIMIT {
                    status["scope"] =
                        json!({"complete":false,"count":total,"limitations":["status row limit"]});
                }
                Some(CallToolResult::structured(status).into())
            }
            _ => None,
        }
    }
    pub async fn export(
        &self,
        local: &Peer<RoleClient>,
        request: CallToolRequestParams,
    ) -> CallToolResponse {
        let Some(args) = request.arguments.as_ref() else {
            return refused("invalid_request", "local");
        };
        let Some(id) = args
            .get("sessionId")
            .or_else(|| args.get("session_ref"))
            .and_then(Value::as_str)
        else {
            return refused("invalid_request", "local");
        };
        let hint = args.get("hostId").and_then(Value::as_str);
        let (host, _, peer) = match self.locate(local, id, hint).await {
            Ok(Some(owner)) => owner,
            Ok(None) => return refused("session_unavailable", hint.unwrap_or("mesh")),
            Err(e) => return e,
        };
        let mut request = request;
        request
            .arguments
            .as_mut()
            .unwrap()
            .insert("hostId".into(), json!(host));
        match call_with_legacy(&peer, request, Duration::from_secs(30)).await {
            Ok(response) => response,
            Err(_) => refused("owner_unreachable", &host),
        }
    }
}
async fn call_once(
    peer: &Peer<RoleClient>,
    request: CallToolRequestParams,
    timeout: Duration,
) -> Result<CallToolResponse, String> {
    let response = tokio::time::timeout(timeout, peer.call_tool_once(request))
        .await
        .map_err(|_| "owner_unreachable".to_owned())?
        .map_err(|error| {
            if let ServiceError::McpError(error) = error
                && herder::application::fleet::is_unknown_tool_response(&json!({"error":error}))
            {
                herder::application::fleet::LEGACY_TOOL_REQUIRED.to_owned()
            } else {
                "owner_unreachable".to_owned()
            }
        })?;
    if let CallToolResponse::Complete(result) = &response
        && result.is_error == Some(true)
        && herder::application::fleet::is_unknown_tool_response(&json!(result))
    {
        return Err(herder::application::fleet::LEGACY_TOOL_REQUIRED.to_owned());
    }
    Ok(response)
}

async fn call_with_legacy(peer: &Peer<RoleClient>, request: CallToolRequestParams, timeout: Duration) -> Result<CallToolResponse, String> {
    let name = request.name.to_string();
    let args = Value::Object(request.arguments.clone().unwrap_or_default());
    match call_once(peer, request.clone(), timeout).await {
        Err(error) if error == herder::application::fleet::LEGACY_TOOL_REQUIRED => {
            let Some((legacy, legacy_args)) =
                herder::mcp::catalog::legacy_peer_fallback(&name, args)
            else {
                return Err(error);
            };
            let mut request = request;
            request.name = legacy.into();
            request.arguments = legacy_args.as_object().cloned();
            call_once(peer, request, timeout).await
        }
        result => result,
    }
}

async fn read(peer: &Peer<RoleClient>, name: &'static str, args: Value) -> Result<Value, String> {
    let request = CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
    let CallToolResponse::Complete(result) = call_with_legacy(peer, request, Duration::from_secs(5)).await? else {
        return Err("owner_unreachable".into());
    };
    let value = result.structured_content.ok_or("invalid_owner_response")?;
    if result.is_error == Some(true) {
        return Err(value["code"]
            .as_str()
            .unwrap_or("invalid_owner_response")
            .into());
    }
    Ok(value)
}
