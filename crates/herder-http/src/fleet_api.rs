//! Fleet cabinet routes mounted inside the owner's authenticated router.
use axum::{
    Router,
    http::{StatusCode, header},
    routing::get,
};

pub fn routes() -> Router {
    Router::new().route(
        "/api/fleet/access",
        get(|| async {
            (
                StatusCode::NO_CONTENT,
                [(header::CACHE_CONTROL, "no-store")],
            )
        }),
    )
}

use axum::{
    Json,
    extract::{Query, State},
    response::Response,
};
use herder::application::fleet::{browser_scope, project_session, session_page, unavailable_page};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Bound by the protected launcher. The browser cannot supply an endpoint or principal.
pub type Reply = Pin<Box<dyn Future<Output = Result<Value, &'static str>> + Send>>;
pub struct Peer {
    pub host: String,
    pub instance: String,
    pub harness: String,
    pub call: Box<dyn Fn(&'static str, Value) -> Reply + Send + Sync>,
}
pub struct Fleet {
    pub local_host: String,
    pub profile: String,
    pub principal: String,
    pub sender: Option<herder::mcp::catalog::DeliveryPeer>,
    pub peers: Vec<Peer>,
}

type Params = HashMap<String, String>;
type ApiError = (StatusCode, Json<Value>);
fn invalid(reason: &'static str) -> ApiError {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"reason":reason,"error":reason})),
    )
}

impl Peer {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn configured(profile: herder::local_owner::scoped_profile::FleetPeerProfile) -> Self {
        use herder::application::fleet::{owner_http::OwnerHttp, relay::Relay};
        use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
        let build = || {
            let endpoint = profile.endpoint.parse().ok()?;
            let mut headers = HeaderMap::new();
            for (name, value) in &profile.headers {
                headers.insert(
                    HeaderName::from_bytes(name.as_bytes()).ok()?,
                    HeaderValue::from_str(value).ok()?,
                );
            }
            Some(match &profile.relay_target {
                Some(target) => Self::native_relay(
                    profile.host.clone(),
                    profile.instance.clone(),
                    profile.harness.clone(),
                    target.clone(),
                    Arc::new(Relay::new(endpoint, headers).ok()?),
                ),
                None => Self::owner_http(
                    profile.host.clone(),
                    profile.instance.clone(),
                    profile.harness.clone(),
                    Arc::new(OwnerHttp::new(endpoint, headers).ok()?),
                ),
            })
        };
        build().unwrap_or_else(|| Self {
            host: profile.host,
            instance: profile.instance,
            harness: profile.harness,
            call: Box::new(|_, _| Box::pin(async { Err("fleet_registry_invalid") })),
        })
    }

    pub fn owner_http(
        host: String,
        instance: String,
        harness: String,
        owner: Arc<herder::application::fleet::owner_http::OwnerHttp>,
    ) -> Self {
        Self {
            host,
            instance,
            harness,
            call: Box::new(move |name, args| {
                let owner = owner.clone();
                Box::pin(async move { owner.call(name, args).await })
            }),
        }
    }

    pub fn native_relay(
        host: String,
        instance: String,
        harness: String,
        target: String,
        relay: Arc<herder::application::fleet::relay::Relay>,
    ) -> Self {
        Self {
            host,
            instance,
            harness,
            call: Box::new(move |name, args| {
                let relay = relay.clone();
                let target = target.clone();
                Box::pin(async move { relay.call(&target, name, args).await })
            }),
        }
    }
    pub async fn call(&self, name: &'static str, args: Value) -> Result<Value, &'static str> {
        let result = (self.call)(name, args.clone()).await;
        if result == Err(herder::application::fleet::LEGACY_TOOL_REQUIRED)
            && let Some((legacy, legacy_args)) = herder::mcp::catalog::flat_to_legacy(name, args)
        {
            return (self.call)(legacy, legacy_args).await;
        }
        result
    }
    async fn read(&self, name: &'static str, args: Value) -> Result<Value, &'static str> {
        tokio::time::timeout(Duration::from_secs(10), self.call(name, args))
            .await
            .map_err(|_| "fleet_read_deadline")?
    }
    async fn metadata(&self) -> Result<Value, &'static str> {
        let response = self
            .read("discover_instances", json!({"node_ref":self.host}))
            .await?;
        let mut matching = response["instances"]
            .as_array()
            .ok_or("fleet_invalid_metadata")?
            .iter()
            .filter(|r| {
                r["node_ref"] == self.host
                    && r["instance_ref"] == self.instance
                    && r["harness"] == self.harness
            });
        let row = matching.next().ok_or("native_owner_identity_mismatch")?;
        if matching.next().is_some() {
            return Err("native_owner_identity_mismatch");
        }
        if row["availability"] == "unavailable" {
            return Err("owner_adapter_unavailable");
        }
        Ok(row.clone())
    }
}

async fn directory(
    State(fleet): State<Arc<Fleet>>,
    Query(query): Query<Params>,
    inventory: bool,
) -> Result<Json<Value>, ApiError> {
    let limit = query
        .get("limit")
        .map(|v| v.parse::<usize>())
        .transpose()
        .map_err(|_| invalid("inventory_page_limit"))?
        .unwrap_or(100);
    if !(1..=100).contains(&limit) {
        return Err(invalid("inventory_page_limit"));
    }
    let cursors: Option<BTreeMap<String, String>> = query
        .get("cursors")
        .map(|s| serde_json::from_str(s))
        .transpose()
        .map_err(|_| invalid("inventory_cursor_invalid"))?;
    let known = |host: &str| fleet.peers.iter().any(|p| p.host == host);
    if query.get("hostId").is_some_and(|h| !known(h)) {
        return Err(invalid("inventory_host_invalid"));
    }
    if cursors
        .as_ref()
        .is_some_and(|cs| cs.keys().any(|h| !known(h)))
    {
        return Err(invalid("inventory_cursor_invalid"));
    }
    let mut tasks = tokio::task::JoinSet::new();
    for (idx, peer) in fleet.peers.iter().enumerate() {
        if query.get("hostId").is_some_and(|h| *h != peer.host)
            || cursors
                .as_ref()
                .is_some_and(|c| !c.contains_key(&peer.host))
        {
            continue;
        }
        let fleet = fleet.clone();
        tasks.spawn(async move {
            let peer = &fleet.peers[idx];
            let meta = peer.metadata().await;
            let list = if inventory && meta.is_ok() {
                Some(
                    peer.read(
                        "session_list",
                        json!({"scope":"all","instance_ref":peer.instance,"node_ref":peer.host}),
                    )
                    .await,
                )
            } else {
                None
            };
            (idx, meta, list)
        });
    }
    #[derive(Default)]
    struct Host {
        live: bool,
        reason: Option<&'static str>,
        create: Vec<String>,
        sessions: BTreeMap<(String, String), Value>,
        partial: bool,
    }
    let mut groups: BTreeMap<String, Host> = BTreeMap::new();
    while let Some(next) = tasks.join_next().await {
        let (idx, meta, list) = next.map_err(|_| invalid("fleet_reader_failed"))?;
        let peer = &fleet.peers[idx];
        let host = groups.entry(peer.host.clone()).or_default();
        let meta = match meta {
            Ok(v) => v,
            Err(reason) => {
                host.reason = Some(reason);
                host.partial = true;
                continue;
            }
        };
        host.live = true;
        let methods = meta
            .pointer("/capabilities/methods")
            .and_then(Value::as_array);
        if matches!(peer.harness.as_str(), "codex" | "opencode" | "zcode")
            && (meta.pointer("/capabilities/create") == Some(&Value::Bool(true))
                || methods.is_some_and(|m| m.iter().any(|v| v == "createSession")))
            && !host.create.contains(&peer.harness)
        {
            host.create.push(peer.harness.clone());
        }
        if let Some(list) = list {
            let value = match list {
                Ok(v) => v,
                Err(reason) => {
                    host.reason = Some(reason);
                    host.partial = true;
                    continue;
                }
            };
            let Some(rows) = value["sessions"].as_array() else {
                host.reason = Some("inventory_page_invalid");
                host.partial = true;
                continue;
            };
            host.partial |= value["complete"] != true || value["native_coverage_complete"] == false;
            for row in rows {
                if let Some((id, session)) =
                    project_session(&peer.host, &peer.instance, &peer.harness, row)
                {
                    if host
                        .sessions
                        .insert((peer.harness.clone(), id), session)
                        .is_some()
                    {
                        host.partial = true;
                    }
                } else {
                    host.partial = true;
                }
            }
        }
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let observed = herder::application::fleet::observed_at(now);
    let mut hosts = Vec::new();
    let mut pages = Vec::new();
    let mut complete = true;
    for (id, host) in groups {
        complete &= !host.partial;
        let mut row = json!({"hostId":id,"label":id,"state":if !host.live{"unavailable"}else if host.create.is_empty(){"metadata_only"}else{"ready"},
            "createHarnesses":host.create,"fetchedAt":host.live.then_some(now),"expiresAt":host.live.then_some(now+60000),"generation":null});
        if let Some(reason) = host.reason {
            row["reason"] = json!(reason);
        }
        hosts.push(row);
        if inventory {
            let cursor = cursors
                .as_ref()
                .and_then(|cs| cs.get(&id))
                .map(String::as_str);
            pages.push(if host.live {
                session_page(&id, &host.sessions, cursor, limit, &observed, host.partial)
                    .map_err(invalid)?
            } else {
                unavailable_page(&id, host.reason.unwrap_or("fleet_unavailable"))
            });
        }
    }
    let scope = browser_scope(&fleet.profile, &fleet.principal);
    Ok(Json(if inventory {
        json!({"hosts":hosts,"pages":pages,"scopeKey":scope})
    } else {
        json!({"hosts":hosts,"complete":complete,"scopeKey":scope,"defaultHostId":fleet.local_host,"sessionReadSupported":true})
    }))
}
pub fn cabinet(fleet: Arc<Fleet>) -> Router {
    routes()
        .merge(
            Router::new()
                .route("/api/fleet/hosts", get(|s, q| directory(s, q, false)))
                .route("/api/fleet/inventory", get(|s, q| directory(s, q, true)))
                .route("/api/fleet/sessions", get(sessions))
                .route("/api/fleet/create", axum::routing::post(create))
                .route("/api/fleet/session", get(session_details))
                .route("/api/fleet/control", get(read_control).post(write_control))
                .with_state(fleet),
        )
        .layer(axum::middleware::map_response(
            |mut result: Response| async move {
                result.headers_mut().insert(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("no-store"),
                );
                result
            },
        ))
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str, ApiError> {
    value[key]
        .as_str()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| invalid("fleet_invalid_request"))
}

impl Fleet {
    async fn session(&self, q: &Params) -> Result<(&Peer, String, Value), ApiError> {
        let host = q
            .get("hostId")
            .ok_or_else(|| invalid("fleet_invalid_target"))?;
        let harness = q
            .get("harness")
            .ok_or_else(|| invalid("fleet_invalid_target"))?;
        let id = q
            .get("sessionId")
            .ok_or_else(|| invalid("fleet_invalid_target"))?;
        let mut found = None;
        for peer in self
            .peers
            .iter()
            .filter(|p| p.host == *host && p.harness == *harness)
        {
            peer.metadata().await.map_err(invalid)?;
            let mapping = peer
                .read(
                    "session_resolve",
                    json!({"node_ref":host,"harness":harness,"native_session_id":id}),
                )
                .await
                .map_err(invalid)?;
            let owner = &mapping["owner"];
            if owner["instance_ref"] != peer.instance {
                continue;
            }
            if owner["native_session_id"] != *id
                || owner["harness"] != *harness
                || owner["node_ref"] != *host
            {
                return Err(invalid("native_owner_identity_mismatch"));
            }
            if found.is_some() {
                return Err(invalid("fleet_ambiguous_target"));
            }
            found = Some((
                peer,
                field(&mapping, "session_ref")?.to_owned(),
                json!({"id":id,"harness":harness,"hostId":host}),
            ));
        }
        found.ok_or((
            StatusCode::NOT_FOUND,
            Json(json!({"reason":"fleet_session_not_found"})),
        ))
    }
}

async fn control(
    fleet: Arc<Fleet>,
    q: Params,
    input: Value,
    write: bool,
) -> Result<Json<Value>, ApiError> {
    let op = field(&input, "operation")?;
    if write != matches!(op, "message" | "stop" | "resume" | "set-target") {
        return Err(invalid("fleet_invalid_control"));
    }
    if op != "details"
        && !matches!(
            q.get("harness").map(String::as_str),
            Some("codex" | "opencode" | "zcode")
        )
    {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({"reason":"fleet_session_invalid"})),
        ));
    }
    let (peer, reference, session) = fleet.session(&q).await?;
    let key = input["inputId"].as_str().filter(|k| !k.is_empty());
    match op {
        "details" | "transcript" => {
            let mut args = json!({"session_ref":reference});
            if let Some(cursor) = input.get("cursor") {
                args["cursor"] = cursor.clone();
            }
            let value = peer.read("session_messages", args).await.map_err(invalid)?;
            let messages = value
                .pointer("/page/messages")
                .and_then(Value::as_array)
                .ok_or_else(|| invalid("fleet_invalid_history"))?;
            let limit = input
                .get("limit")
                .map(|v| {
                    v.as_u64()
                        .filter(|n| (1..=100).contains(n))
                        .ok_or_else(|| invalid("inventory_page_limit"))
                })
                .transpose()?
                .unwrap_or(100) as usize;
            let start = messages.len().saturating_sub(limit);
            Ok(Json(
                json!({"session":session,"messages":messages[start..],"history":{"complete":start==0 && value["page"]["complete"]==true,"nextCursor":value["page"]["next_cursor"]}}),
            ))
        }
        "message-status" => {
            let key = key.ok_or_else(|| invalid("fleet_input_id_required"))?;
            let result = peer
                .read(
                    "deliver_receipt",
                    json!({"session_ref":reference,"request_key":key}),
                )
                .await
                .map_err(invalid)?;
            Ok(Json(receipt(key, &result)))
        }
        "message" => {
            let key = key.ok_or_else(|| invalid("fleet_input_id_required"))?;
            let mode = match input["mode"].as_str() {
                None | Some("queue") => "queue",
                Some("steer") => "current",
                _ => return Err(invalid("fleet_invalid_mode")),
            };
            let message = field(&input, "message")?;
            let args = json!({"mode":mode,"message":message,"sender":fleet.sender,"session_ref":reference,"request_key":key});
            match peer.call("deliver_message", args).await {
                Ok(result) => Ok(Json(receipt(key, &result))),
                Err(
                    "fleet_owner_unavailable"
                    | "fleet_invalid_response"
                    | "fleet_rpc_identity_mismatch"
                    | "gptadmin_unavailable"
                    | "gptadmin_deadline"
                    | "gptadmin_missing_response"
                    | "gptadmin_invalid_response"
                    | "gptadmin_rpc_failed"
                    | "gptadmin_response_limit"
                    | "gptadmin_job_identity_missing",
                ) => {
                    let result = peer
                        .read(
                            "deliver_receipt",
                            json!({"session_ref":reference,"request_key":key}),
                        )
                        .await;
                    match result {
                        Ok(v) if v["found"] == true => {
                            use herder::domain::{
                                adapter::{DispatchPlan, SendMode},
                                address::{InstanceRef, NodeRef, SessionAddress},
                            };
                            let address = SessionAddress {
                                instance: InstanceRef {
                                    node: NodeRef(peer.host.clone()),
                                    instance_id: peer.instance.clone(),
                                },
                                native_session_id: field(&session, "id")?.to_owned(),
                            };
                            let expected = herder::application::reconcile::dispatch_payload_binding(
                                &DispatchPlan {
                                    target: address,
                                    mode: if mode == "queue" {
                                        SendMode::Queue
                                    } else {
                                        SendMode::Current
                                    },
                                    expected_turn: None,
                                },
                                message,
                            );
                            if v["request_key"] != key
                                || v["session_ref"] != reference
                                || v["payload_hash"] != expected
                            {
                                return Err((
                                    StatusCode::CONFLICT,
                                    Json(json!({"inputId":key,"error":"request_key_conflict"})),
                                ));
                            }
                            Ok(Json(receipt(key, &v)))
                        }
                        Ok(_) => Err((
                            StatusCode::BAD_GATEWAY,
                            Json(json!({"inputId":key,"admissionUnknown":true})),
                        )),
                        Err(_) => Err((
                            StatusCode::BAD_GATEWAY,
                            Json(json!({"inputId":key,"admissionUnknown":true})),
                        )),
                    }
                }
                Err(code) => Err((
                    StatusCode::CONFLICT,
                    Json(json!({"inputId":key,"error":code})),
                )),
            }
        }
        "set-target" => {
            let current = peer
                .read("session_context", json!({"session_ref":reference}))
                .await
                .map_err(invalid)?;
            let workspace = &current["workspace"];
            let host = input["hostId"]
                .as_str()
                .or(workspace["node_ref"].as_str())
                .unwrap_or(peer.host.as_str());
            let cwd = input["cwd"]
                .as_str()
                .or(workspace["path"].as_str())
                .ok_or_else(|| invalid("fleet_workspace_required"))?;
            if !std::path::Path::new(cwd).is_absolute()
                || !fleet.peers.iter().any(|p| p.host == host)
            {
                return Err(invalid("fleet_workspace_invalid"));
            }
            if workspace["path"] == cwd && workspace["node_ref"] == host {
                return Ok(Json(json!({"state":"unchanged","hostId":host,"cwd":cwd})));
            }
            let revision = current["workspace_revision"]
                .as_u64()
                .ok_or_else(|| invalid("fleet_workspace_unavailable"))?;
            let key = key.map(str::to_owned).unwrap_or_else(|| {
                browser_scope(&reference, &json!([revision, host, cwd]).to_string())
            });
            let result=peer.call("session_set_workspace",json!({"session_ref":reference,"request_key":key,"workspace":{"node_ref":host,"path":cwd}})).await;
            let observed = match result {
                Ok(v) => v,
                Err(_) => peer
                    .read("session_context", json!({"session_ref":reference}))
                    .await
                    .map_err(invalid)?,
            };
            if observed["workspace"]["node_ref"] != host || observed["workspace"]["path"] != cwd {
                return Err(invalid("fleet_workspace_unconfirmed"));
            }
            Ok(Json(json!({"state":"updated","hostId":host,"cwd":cwd})))
        }
        "stop" | "resume" => {
            let key = key.ok_or_else(|| invalid("fleet_input_id_required"))?;
            let name = if op == "stop" {
                "session_stop"
            } else {
                "session_resume"
            };
            peer.call(name, json!({"session_ref":reference,"request_key":key}))
                .await
                .map(Json)
                .map_err(invalid)
        }
        _ => Err(invalid("fleet_unsupported_control")),
    }
}
fn receipt(key: &str, v: &Value) -> Value {
    let mut reply = json!({"inputId":key,"receipt":v});
    match v["state"].as_str().or(v["outcome"].as_str()) {
        Some("confirmed") => reply["admitted"] = json!(true),
        Some("prepared" | "admitted" | "dispatching") => reply["pending"] = json!(true),
        Some("rejected") => reply["error"] = json!("delivery rejected"),
        _ => reply["admissionUnknown"] = json!(true),
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn successful_owner_delivery_with_unknown_tool_text_is_not_retried() {
        use axum::{Router, routing::post};
        use herder::application::fleet::owner_http::OwnerHttp;

        let calls = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&calls);
        let app = Router::new().route(
            "/",
            post(move |Json(request): Json<Value>| {
                let observed = Arc::clone(&observed);
                async move {
                    observed
                        .lock()
                        .unwrap()
                        .push(request["params"]["name"].clone());
                    Json(json!({"jsonrpc":"2.0","id":request["id"],"result":{
                        "structuredContent":{"message":"Fixed an unknown tool error"},
                        "content":[{"type":"text","text":"Fixed an unknown tool error"}],
                        "isError":false
                    }}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let owner = OwnerHttp::new(endpoint.parse().unwrap(), Default::default()).unwrap();
        let peer = Peer::owner_http(
            "host".into(),
            "instance".into(),
            "codex".into(),
            Arc::new(owner),
        );
        let reply = peer
            .call(
                "deliver_message",
                json!({"session_ref":"s","message":"m","request_key":"k"}),
            )
            .await;
        server.abort();
        assert_eq!(*calls.lock().unwrap(), vec![json!("deliver_message")]);
        assert_eq!(reply.unwrap()["message"], "Fixed an unknown tool error");
    }

    #[tokio::test]
    async fn peer_retries_flat_inventory_stop_and_delivery_names_once_for_legacy_owner() {
        let calls = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let observed = calls.clone();
        let peer = Peer {
            host: "old".into(),
            instance: "instance".into(),
            harness: "codex".into(),
            call: Box::new(move |name, args| {
                observed.lock().unwrap().push((name.into(), args.clone()));
                Box::pin(async move {
                    if matches!(name, "session_list" | "session_stop" | "deliver_message") {
                        Err(herder::application::fleet::LEGACY_TOOL_REQUIRED)
                    } else {
                        Ok(json!({"name":name,"args":args}))
                    }
                })
            }),
        };

        for (name, args, legacy) in [
            ("session_list", json!({}), "sessions"),
            ("session_stop", json!({"session_ref":"s","request_key":"k"}), "stop"),
            ("deliver_message", json!({"session_ref":"s","message":"m"}), "deliver"),
        ] {
            let result = peer.call(name, args).await.unwrap();
            assert_eq!(result["name"], legacy);
        }
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 6);
        assert_eq!(calls[1].1["action"], "list");
        assert_eq!(calls[3].1["action"], "stop");
        assert_eq!(calls[5].1["action"], "session");
    }
}
async fn session_details(
    State(fleet): State<Arc<Fleet>>,
    Query(q): Query<Params>,
) -> Result<Json<Value>, ApiError> {
    let host = q.get("hostId").cloned();
    let details = control(fleet, q, json!({"operation":"details"}), false).await?;
    Ok(Json(json!({"hostId":host,"details":details.0})))
}
async fn read_control(
    State(fleet): State<Arc<Fleet>>,
    Query(q): Query<Params>,
) -> Result<Json<Value>, ApiError> {
    let mut value = json!(q);
    if let Some(raw) = q.get("limit") {
        value["limit"] = json!(
            raw.parse::<u64>()
                .map_err(|_| invalid("inventory_page_limit"))?
        );
    }
    control(fleet, q, value, false).await
}
async fn write_control(
    State(fleet): State<Arc<Fleet>>,
    Query(q): Query<Params>,
    Json(value): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    control(fleet, q, value, true).await
}

async fn sessions(
    state: State<Arc<Fleet>>,
    Query(mut q): Query<Params>,
) -> Result<Json<Value>, ApiError> {
    let limit = q
        .remove("limit")
        .map(|s| s.parse::<usize>())
        .transpose()
        .map_err(|_| invalid("fleet_limit_invalid"))?
        .unwrap_or(12);
    if !(1..=12).contains(&limit) {
        return Err(invalid("fleet_limit_invalid"));
    }
    let directory = directory(state, Query(q), true).await?.0;
    let mut groups = Vec::new();
    let mut complete = true;
    let mut total = 0;
    for page in directory["pages"].as_array().into_iter().flatten() {
        complete &= page["partial"] == false;
        total += page["total"].as_u64().unwrap_or_default() as usize;
        let mut group = page["sessions"].as_array().cloned().unwrap_or_default();
        group.sort_by(|a, b| b["lastActivity"].as_str().cmp(&a["lastActivity"].as_str()));
        groups.push(group);
    }
    let mut sessions = Vec::new();
    for i in 0..limit {
        for group in &groups {
            if sessions.len() >= limit {
                break;
            }
            if let Some(session) = group.get(i) {
                let mut row = session.clone();
                let a = &session["address"];
                row["key"] =
                    json!(json!([a["hostId"], a["harness"], a["nativeSessionId"]]).to_string());
                sessions.push(row);
            }
        }
    }
    let limited = total > sessions.len();
    Ok(Json(
        json!({"hosts":directory["hosts"],"sessions":sessions,"limited":limited,"complete":complete&&!limited}),
    ))
}

async fn create(
    State(fleet): State<Arc<Fleet>>,
    Json(request): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let id = field(&request, "inputId")?;
    let host = field(&request, "hostId")?;
    let harness = field(&request, "harness")?;
    let _ = field(&request, "name")?;
    let cwd = field(&request, "cwd")?;
    if !std::path::Path::new(cwd).is_absolute()
        || !matches!(harness, "codex" | "zcode" | "opencode")
        || (harness != "codex"
            && (request.get("serviceTier").is_some() || request.get("reasoningEffort").is_some()))
    {
        return Err(invalid("invalid_create_request"));
    }
    let reject = |reason| {
        (
            StatusCode::CONFLICT,
            Json(json!({"inputId":id,"state":"not_attempted","retryable":false,"reason":reason})),
        )
    };
    let mut selected = fleet
        .peers
        .iter()
        .filter(|p| p.host == host && p.harness == harness);
    let Some(peer) = selected.next() else {
        return Ok(reject("native_create_unavailable"));
    };
    if selected.next().is_some() {
        return Ok(reject("ambiguous_owner_instance"));
    }
    if peer.metadata().await.is_err() {
        return Ok(reject("native_preflight_read_failed"));
    }
    let mut args = json!({"instance_ref":peer.instance,"name":request["name"],"cwd":cwd});
    for field in ["model", "reasoningEffort", "serviceTier"] {
        if let Some(value) = request.get(field) {
            args[field] = value.clone();
        }
    }
    let result = peer.call("session_create_named",args).await.map(|row| {
        if row["effect"] == "none" {
            json!({"inputId":id,"state":"not_attempted","reason":row["code"],"retryable":false})
        } else {
            json!({"inputId":id,"state":row["state"],"address":{"hostId":host,"harness":harness,"nativeSessionId":row["address"]["native_session_id"]},"launchCwd":row["launchCwd"],"retryable":false})
        }
    });
    if let Ok(receipt) = result
        && receipt["inputId"] == id
    {
        if receipt["state"] == "not_attempted" {
            return Ok((StatusCode::CONFLICT, Json(receipt)));
        }
        if receipt["state"] == "created"
            && receipt.pointer("/address/hostId") == Some(&json!(host))
            && receipt.pointer("/address/harness") == Some(&json!(harness))
            && receipt
                .pointer("/address/nativeSessionId")
                .and_then(Value::as_str)
                .is_some_and(|id| !id.is_empty())
            && receipt["launchCwd"]
                .as_str()
                .is_some_and(|v| std::path::Path::new(v).is_absolute())
        {
            return Ok((StatusCode::CREATED, Json(receipt)));
        }
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(
            json!({"inputId":id,"state":"unknown","retryable":false,"reason":"native_creation_receipt_unverified"}),
        ),
    ))
}

#[cfg(test)]
mod flat_retry_tests {
    use super::Peer;
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn peer_retries_inventory_stop_and_delivery_once() {
        let seen = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let captured = seen.clone();
        let peer = Peer {
            host: "old".into(),
            instance: "instance".into(),
            harness: "codex".into(),
            call: Box::new(move |name, args| {
                captured.lock().unwrap().push((name.into(), args.clone()));
                Box::pin(async move {
                    if matches!(name, "session_list" | "session_stop" | "deliver_message") {
                        Err(herder::application::fleet::LEGACY_TOOL_REQUIRED)
                    } else {
                        Ok(json!({"name":name}))
                    }
                })
            }),
        };
        for name in ["session_list", "session_stop", "deliver_message"] {
            peer.call(name, json!({})).await.unwrap();
        }
        let seen = seen.lock().unwrap();
        assert_eq!(seen[1].0, "sessions");
        assert_eq!(seen[3].0, "stop");
        assert_eq!(seen[5].0, "deliver");
        assert_eq!(seen[1].1["action"], "list");
        assert_eq!(seen[3].1["action"], "stop");
        assert_eq!(seen[5].1["action"], "session");
    }
}
