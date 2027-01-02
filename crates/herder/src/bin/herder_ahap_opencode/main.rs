use base64::{Engine, engine::general_purpose::STANDARD};
use herder::{
    adapters::{
        ahap_contract as wire,
        ahap_dispatch::{Call, Fault, Profile, stdio},
        opencode::{
            connection::{OpenCodeAuth, OpenCodeConnection},
            create::OpenCodeCreateControl,
            extension_set,
            extensions::{self, ExtensionReadError},
            read::{OpenCodeSession, OpenCodeSessionPage, OpenCodeSessionReader, message_cursor_exhausted},
        },
    },
    application::{
        models::opencode::catalog,
        target::{NativeCreateControl, NativeCreateOutcome},
    },
    config,
    domain::{address::{InstanceRef, NodeRef, SessionAddress}, extensions::ExtensionKind},
};
use serde_json::{Value, json};
use std::{env, io};
mod control;
mod events;
mod lifecycle;

const METHODS: &[&str] = &[
    "init",
    "listSessions",
    "getSession",
    "getParent",
    "listChildren",
    "forkSession",
    "recover",
    "renameSession",
    "getPermissionState",
    "respondPermission",
    "setPermissions",
    "getSessionMessages",
    "getSessionMessagesPage",
    "observeTurn",
    "getFirstUserMessage",
    "getNativeMessageLinkage",
    "getTranscript",
    "getRawTranscript",
    "readModelCatalog",
    "listModels",
    "listExtensions",
    "applyExtension",
    "applySkillSwitch",
    "createSession",
    "sendMessage",
    "stopSession",
    "cancelTurn",
    "getMessageAdmission",
    "subscribeEvents",
    "pollEvents",
];
const BAD: Fault = Fault { code: -32602, message: "Invalid OpenCode parameters", data: None };
const FAILED: Fault = Fault { code: -32000, message: "OpenCode observation unavailable", data: None };
type Reply = Result<Value, Fault>;

fn query(method: &str, n: u32) -> String {
    match method {
        "getFirstUserMessage" => "limit=5&order=asc&type=user".into(),
        "getNativeMessageLinkage" => "limit=20&order=desc".into(),
        _ => format!("limit={}&order=desc", (n.min(200) * 3).min(200)),
    }
}

fn message(row: &Value) -> Reply {
    if row["type"] == "synthetic" {
        return Ok(herder::adapters::opencode::watchdog::synthetic(row).unwrap_or(Value::Null));
    }
    let info = &row["info"];
    let field = |k: &str| row[k].as_str().or_else(|| info[k].as_str()).filter(|s| !s.is_empty());
    let role = match field("type").or_else(|| field("role")) {
        Some("user") => "user",
        Some("assistant") => "assistant",
        _ => return Ok(Value::Null),
    };
    let id = field("id").ok_or(FAILED)?;
    let mut parts = vec![];
    let mut text = vec![];
    let mut tools = vec![];
    let mut has_client_tool_call = false;
    for p in row["content"].as_array().or_else(|| row["parts"].as_array()).into_iter().flatten() {
        match p["type"].as_str() {
            Some("text" | "reasoning") => {
                let t = p["text"].as_str().ok_or(FAILED)?;
                let kind = if p["type"] == "text" {
                    text.push(t);
                    "text"
                } else {
                    "thinking"
                };
                parts.push(json!({"type":kind,"text":t}));
            }
            Some("tool" | "tool_call") => {
                has_client_tool_call |= p["metadata"]["providerExecuted"] != true;
                let name = p["tool"].as_str().or_else(|| p["name"].as_str()).ok_or(FAILED)?;
                if !tools.contains(&name) {
                    tools.push(name)
                }
                parts.push(
                    json!({"type":"tool_call","name":name,"input":p.get("input").unwrap_or(&p["state"]["input"])}),
                );
            }
            _ => (),
        }
    }
    if text.is_empty()
        && let Some(t) = field("text")
    {
        text.push(t);
        parts.push(json!({"type":"text","text":t}));
    }
    let mut out = json!({"role":role,"id":id,"parts":parts});
    if !text.is_empty() {
        out["text"] = json!(text.join("\n"))
    } else if !tools.is_empty() {
        out["text"] = json!(format!("Инструмент: {}", tools.join(", ")))
    }
    for (key, native) in
        [("nativeParentMessageId", "parentID"), ("turnId", "turnId"), ("phase", "finish"), ("sessionId", "sessionID")]
    {
        if let Some(s) = field(native) {
            out[key] = json!(s)
        }
    }
    if let Some(mid) = info["id"].as_str() {
        if mid != id {
            return Err(FAILED);
        }
        out["nativeMessageId"] = json!(mid)
    }
    let source = if info.is_object() { info } else { row };
    if role == "user"
        && let Some(input) = source["metadata"]["agentHerderInputId"].as_str().filter(|s| !s.is_empty())
    {
        out["inputId"] = json!(input);
        if id.strip_prefix("msg_").is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric())) {
            out["nativeMessageId"] = json!(id)
        }
    }
    if let (Some(p), Some(m)) = (row["model"]["providerID"].as_str(), row["model"]["id"].as_str()) {
        out["model"] = json!(format!("{p}/{m}"))
    }
    let time = if source["time"].is_object() { &source["time"] } else { &row["time"] };
    if let Some(t) = time["created"].as_i64().and_then(chrono::DateTime::from_timestamp_millis) {
        out["timestamp"] = json!(t.to_rfc3339())
    }
    // OpenCode loops after client tool calls even when the provider says "stop".
    if role == "assistant" && out["phase"] == "stop" && !has_client_tool_call && source["error"].is_null()
        && row["error"].is_null()
        && time["created"].as_i64().zip(time["completed"].as_i64())
            .is_some_and(|(created, completed)| created >= 0 && completed >= created && completed > 0)
    {
        out["endTurn"] = json!(true);
        out["completionStatus"] = json!("finished_successfully");
    }
    serde_json::from_value::<wire::SessionMessageView>(out.clone()).map_err(|_| FAILED)?;
    Ok(out)
}

fn project(method: &str, rows: &[Value], limit: usize) -> Reply {
    let mut views = rows.iter().map(message).collect::<Result<Vec<_>, _>>()?;
    views.retain(|v| !v.is_null());
    if method == "getFirstUserMessage" {
        return Ok(views.into_iter().find(|m| m["role"] == "user").unwrap_or_default());
    }
    if method == "getNativeMessageLinkage" {
        let mut link = json!({});
        if let Some(u) = views.iter().find(|v| v["role"] == "user") {
            link["latestUserId"] = u["id"].clone()
        }
        if let Some(a) = views.iter().find(|v| v["role"] == "assistant") {
            link["finalAssistantId"] = a["id"].clone();
            if let Some(p) = a.get("nativeParentMessageId") {
                link["finalAssistantNativeParentMessageId"] = p.clone()
            }
        }
        return Ok(link);
    }
    if views.is_empty() && !rows.is_empty() {
        return Ok(Value::Null);
    }
    views.truncate(limit);
    views.reverse();
    if method == "getTranscript" {
        let lines = views
            .iter()
            .filter_map(|m| {
                Some(format!(
                    "{}: {}",
                    m["role"].as_str()?,
                    m["text"].as_str()?.chars().take(2000).collect::<String>()
                ))
            })
            .collect::<Vec<_>>();
        return Ok(json!((!lines.is_empty()).then(|| lines.join("\n\n"))));
    }
    Ok(Value::Array(views))
}

fn message_history(raw: &Value, id: &str, limit: usize) -> Reply {
    let rows = raw["data"].as_array().ok_or(FAILED)?;
    if rows.iter().any(|row| !scoped(row, id)) {
        return Err(FAILED);
    }
    let messages = project("getSessionMessages", rows, limit)?;
    if messages.is_null() {
        return Ok(Value::Null);
    }
    // Check the native cursor before using the projected (filtered, capped) rows.
    let complete = message_cursor_exhausted(raw) && rows.len() <= limit;
    Ok(json!({"sessionId":id,"source":"native-db","messages":messages,"complete":complete}))
}

fn session(s: OpenCodeSession, has_job: bool) -> Reply {
    let updated = chrono::DateTime::from_timestamp_millis(s.time.updated as i64).ok_or(FAILED)?;
    let mut meta = json!({});
    if let Some(p) = s.parent_session_id {
        meta["parentID"] = json!(p)
    }
    if s.time.archived.is_some() {
        meta["archived"] = json!(true)
    }
    let status = if s.needs_permission == Some(true) {
        "needs_input"
    } else if has_job || s.time.is_busy() == Some(true) {
        "running"
    } else {
        "idle"
    };
    if status == "idle" && matches!(s.outcome.as_deref(), Some("failed" | "interrupted")) {
        meta["continuationBlocked"] = json!(true);
    }
    let mut out = json!({"id":s.address.native_session_id,"hostId":s.address.instance.node.0,"harness":"opencode","cwd":s.directory,"title":s.title.unwrap_or_default(),"status":status,"lastActivity":updated.to_rfc3339(),"needsPermission":s.needs_permission.unwrap_or(false),"meta":meta});
    if let Some(m) = s.model {
        out["model"] = json!(m)
    }
    Ok(out)
}

fn archive(bytes: &[u8], location: String) -> Reply {
    #[derive(serde::Deserialize)]
    struct Page {
        data: Vec<Value>,
    }
    let mut rows = vec![];
    for page in serde_json::Deserializer::from_slice(bytes).into_iter::<Page>() {
        rows.extend(page.map_err(|_| FAILED)?.data)
    }
    Ok(
        json!({"bytes_base64":STANDARD.encode(serde_json::to_vec(&rows).map_err(|_|FAILED)?),"complete":true,"source":{"kind":"native-api","location":location,"format":"json"},"timestampCoverage":"partial","limitations":[]}),
    )
}

fn model_action(method: &str, rows: &[Value], options: Option<&wire::CreateSessionOptions>) -> Reply {
    let mut ids = std::collections::BTreeSet::new();
    let mut candidates = vec![];
    let wanted = options.and_then(|o| o.model.as_deref());
    for row in rows {
        let provider = row["providerID"].as_str().ok_or(FAILED)?;
        let key = row["id"].as_str().or_else(|| row["modelID"].as_str()).ok_or(FAILED)?;
        let native = row["modelID"].as_str().unwrap_or(key);
        if provider.is_empty() || key.is_empty() || native.is_empty() {
            return Err(FAILED);
        }
        ids.insert(format!("{provider}/{native}"));
        if let Some((p, m)) = wanted.and_then(|s| s.split_once('/'))
            && p == provider
            && (key == m || native == m)
        {
            candidates.push((key != m, key, p))
        }
    }
    let Some(o) = options else {
        if method == "listModels" {
            return Ok(json!(ids));
        }
        return Ok(json!({"source":"live","models":ids.into_iter().map(|id|json!({"id":id})).collect::<Vec<_>>()}));
    };
    let mut spec = json!({"title":o.name,"location":{"directory":o.cwd}});
    if wanted.is_some() {
        let (_, key, p) = candidates.into_iter().min().ok_or(BAD)?;
        spec["model"] = json!({"id":key,"providerID":p})
    }
    if o.full_access == Some(true) {
        spec["permissions"] = json!([{"action":"*","resource":"*","effect":"allow"}])
    }
    Ok(spec)
}

async fn get(peer: &OpenCodeConnection, path: &str) -> Reply {
    let response = peer
        .request("ahap.read", reqwest::Method::GET, path)
        .map_err(|_| FAILED)?
        .send()
        .await
        .map_err(|_| FAILED)?;
    if !response.status().is_success() {
        return Err(FAILED);
    }
    response.json().await.map_err(|_| FAILED)
}

fn valid(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

#[derive(Default)]
struct Listing {
    jobs: std::collections::BTreeSet<String>,
    seen: std::collections::HashSet<String>,
    rows: Vec<Value>,
}
impl Listing {
    fn append(
        &mut self,
        page: OpenCodeSessionPage,
        cwd: Option<&str>,
        limit: usize,
    ) -> Result<Option<String>, Fault> {
        for s in page.sessions {
            if cwd.is_none_or(|dir| dir == s.directory) {
                let has_job = self.jobs.contains(&s.address.native_session_id);
                self.rows.push(session(s, has_job)?)
            }
            if self.rows.len() == limit {
                return Ok(None);
            }
        }
        if let Some(next) = &page.next
            && (next.is_empty() || !self.seen.insert(next.clone()) || self.seen.len() >= 100)
        {
            return Err(FAILED);
        }
        Ok(page.next)
    }
}

fn scoped(row: &Value, id: &str) -> bool {
    [row.get("sessionID"), row.get("sessionId"), row["info"].get("sessionID")].into_iter().flatten().all(|s| s == id)
}

fn parent(row: &Value, id: &str, mid: &str) -> Option<String> {
    let row = row.get("data").unwrap_or(row);
    if !scoped(row, id) || row["id"] != mid || row["info"].get("id").is_some_and(|s| s != mid) {
        return None;
    }
    row["parentID"].as_str().or_else(|| row["info"]["parentID"].as_str()).filter(|p| valid(p)).map(str::to_owned)
}

async fn invoke(peer: &OpenCodeConnection, c: &Call) -> Reply {
    let method = c.method();
    let reader = OpenCodeSessionReader::new(peer.clone());
    let address = |native_session_id| SessionAddress { instance: peer.instance().clone(), native_session_id };
    let opts = c.params.options.clone().unwrap_or(json!({}));
    match method {
        "init" => return Ok(Value::Null),
        "listSessions" => {
            let o: wire::ListSessionsOptions = serde_json::from_value(opts).map_err(|_| BAD)?;
            let limit = o.limit.map_or(50, |n| n.get() as usize);
            let mut cursor = None;
            let mut listing = Listing { jobs: reader.job_sessions(None).await, ..Default::default() };
            loop {
                let page = reader
                    .list_recent_sessions(method, cursor.as_deref(), limit.min(100) as u32)
                    .await
                    .map_err(|_| FAILED)?;
                cursor = listing.append(page, o.cwd.as_deref(), limit)?;
                if cursor.is_none() {
                    return Ok(Value::Array(listing.rows));
                }
            }
        }
        "listModels" | "readModelCatalog" => {
            return model_action(method, &catalog(peer).await.ok_or(FAILED)?, None);
        }
        "listExtensions" => {
            let o: wire::ListExtensionsOptions = serde_json::from_value(opts).map_err(|_| BAD)?;
            let kinds = o.kind.map_or(ExtensionKind::ALL.to_vec(), |kind| vec![kind]);
            return match extensions::list(peer, &kinds, o.cwd.as_deref()).await {
                Ok(rows) => serde_json::to_value(rows).map_err(|_| FAILED),
                Err(ExtensionReadError::ProjectNotFound) => Err(Fault { message: "Project directory not found", ..BAD }),
                Err(ExtensionReadError::Unavailable) => Err(FAILED),
            };
        }
        "applySkillSwitch" => {
            let options: wire::SkillSwitchOptions = serde_json::from_value(opts).map_err(|_| BAD)?;
            let results = extension_set::apply_skill_switch(peer, &options.changes).await
                .map_err(|code| Fault {
                    message: code,
                    data: Some(json!({"outcome":"not_submitted","notSubmitted":true,"admitted":false,"reason":code})),
                    ..FAILED
                })?;
            let rows = options.changes.into_iter().zip(results).map(|(change, result)| {
                match result {
                    Ok(receipt) => json!({"name":change.name,"receipt":receipt}),
                    Err(code) => json!({"name":change.name,"code":code}),
                }
            }).collect();
            return Ok(Value::Array(rows));
        }
        "applyExtension" => {
            let change = serde_json::from_value(opts).map_err(|_| BAD)?;
            return match extension_set::apply(peer, &change).await {
                Ok(receipt) => serde_json::to_value(receipt).map_err(|_| FAILED),
                Err(code) => Err(Fault {
                    message: code,
                    data: Some(json!({"outcome":"not_submitted","notSubmitted":true,"admitted":false,"reason":code})),
                    ..FAILED
                }),
            };
        }
        "createSession" => {
            let o: wire::CreateSessionOptions = serde_json::from_value(opts).map_err(|_| BAD)?;
            let rows = if o.model.is_some() { catalog(peer).await.ok_or(FAILED)? } else { vec![] };
            let spec = model_action(method, &rows, Some(&o))?;
            let unknown = Fault { message: "Create outcome unknown; do not retry", ..FAILED };
            let control = OpenCodeCreateControl::new(peer.clone());
            let NativeCreateOutcome::Confirmed { native_session_id, .. } =
                control.create_once(method, &spec.to_string()).await
            else {
                return Err(unknown);
            };
            let created = reader.get_session(&address(native_session_id.clone()), method).await;
            return created
                .ok()
                .filter(|s| s.directory == o.cwd)
                .and_then(|s| session(s, false).ok())
                .ok_or(Fault { data: Some(json!({"sessionId":native_session_id})), ..unknown });
        }
        _ => (),
    }
    let id = c.params.id.as_deref().filter(|s| s.starts_with("ses") && valid(s)).ok_or(BAD)?;
    let addr = address(id.into());
    let path = format!("/api/session/{id}/message");
    match method {
        "getParent" | "listChildren" | "forkSession" | "recover" | "renameSession"
        | "getPermissionState" | "respondPermission" | "setPermissions" => lifecycle::run(peer, c, id).await,
        "sendMessage" if opts["origin"] == "automation" => control::continue_turn(peer, &addr, &opts).await,
        "sendMessage" => control::send(peer, &addr, control::prompt(opts)?).await,
        "stopSession" | "cancelTurn" => Ok(control::stop(peer, id).await),
        "getMessageAdmission" => {
            if let Some(cwd) = &c.params.cwd {
                let session = reader.get_session(&addr, method).await.map_err(|_| FAILED)?;
                if session.directory != *cwd { return Err(BAD); }
            }
            let raw = get(peer, &format!("{path}?limit=100&type=user&order=desc")).await?;
            Ok(control::lookup(id, c.params.input_id.as_deref().ok_or(BAD)?, raw["data"].as_array().ok_or(FAILED)?))
        }
        "getSession" => match reader.get_session(&addr, method).await {
            Ok(s) => session(s, reader.has_job(id).await),
            Err(_) if reader.confirms_missing_session(id).await => Ok(Value::Null),
            Err(_) => Err(FAILED),
        },
        "observeTurn" => {
            let evidence = reader.read_workflow_evidence(&addr, c.params.turn_id.as_deref()).await;
            serde_json::to_value(wire::ObserveTurnResult {
                session_id: id.into(),
                turn_id: c.params.turn_id.clone(),
                observation: evidence.observation(c.params.last_message_id.as_deref()),
            }).map_err(|_| FAILED)
        }
        "getRawTranscript" => match reader.raw_transcript(&addr).await {
            Ok((bytes, _)) => archive(&bytes, format!("{}{path}", peer.endpoint().as_str().trim_end_matches('/'))),
            Err(_) => Ok(Value::Null),
        },
        "getSessionMessagesPage" => {
            let n = c.params.limit.unwrap_or(200).min(200);
            let raw = get(peer, &format!("{path}?{}", query(method, n))).await?;
            message_history(&raw, id, n as usize)
        },
        _ => {
            let n = c.params.limit.unwrap_or(if method == "getTranscript" { 50 } else { 3 }).min(200);
            let raw = get(peer, &format!("{path}?{}", query(method, n))).await?;
            let rows = raw["data"].as_array().ok_or(FAILED)?;
            if rows.iter().any(|r| !scoped(r, id)) {
                return Err(FAILED);
            }
            let mut out = project(method, rows, n as usize)?;
            if let Some(mid) = out["finalAssistantId"].as_str().filter(|m| valid(m))
                && out["finalAssistantNativeParentMessageId"].is_null()
                && let Ok(exact) = get(peer, &format!("{path}/{mid}")).await
                && let Some(p) = parent(&exact, id, mid)
            {
                out["finalAssistantNativeParentMessageId"] = json!(p)
            }
            Ok(out)
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let instance =
        InstanceRef { node: NodeRef(env::var("AHAP_HOST_ID")?), instance_id: env::var("AHAP_INSTANCE_ID")? };
    let config = config::Profile {
        runtime_cwd: env::current_dir()?,
        worktree_root: env::current_dir()?,
        endpoint: Some(env::var("OPENCODE_URL")?),
        secret_ref: None,
    };
    let auth = env::var("OPENCODE_SERVER_PASSWORD")
        .ok()
        .map(|p| OpenCodeAuth::new(env::var("OPENCODE_SERVER_USERNAME").unwrap_or_else(|_| "opencode".into()), p));
    let peer = OpenCodeConnection::open(instance, &config, auth).await?;
    let profile = Profile::new("opencode", METHODS).map_err(|e| e.message)?.with_local_manifest().with_launcher_caps(&["liveEmptyValid", "liveEmptyComplete", "coldErrorRecovery", "stopFence", "operatorQuestion", "suppressNonpersonalNotice", "quotaFallback", "inventory", "nativeInventory", "permissionReplyReadbackV1", "permissionReplyDetailV1", "renameSessionExpectedTitleV1"]);
    events::serve(profile.with_synthetic_queue(peer.api().has_synthetic_queue), peer).await?;
    Ok(())
}

#[cfg(test)]
mod tests;
