mod local;
mod mesh;
#[cfg(test)]
mod tests;
use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use futures_util::future::join_all;
use herder::application::scoped_stop::migration_quarantine::digest;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::SystemTime,
};

type Reply = Result<Json<Value>, (StatusCode, Json<Value>)>;
fn fail(code: StatusCode, msg: &str) -> (StatusCode, Json<Value>) {
    (code, Json(json!({"ok":false,"error":msg})))
}
fn now() -> String {
    chrono::DateTime::<chrono::Utc>::from(SystemTime::now())
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
struct Context {
    home: PathBuf,
    policy_dir: PathBuf,
    host: String,
    owner: Option<String>,
    peers: Vec<String>,
    identity: Mutex<(String, String)>,
    lock: Mutex<()>,
}
type C = Arc<Context>;
pub(super) fn routes(home: PathBuf, host: String) -> Router {
    let owner = std::env::var("AGENT_HERDER_COMMON_SETTINGS_OWNER")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let peers = mesh::peers(&host);
    Router::new()
        .route("/api/settings/common", get(read))
        .route("/api/settings/common/sync", post(sync))
        .route("/api/settings/common/opt-in", post(opt))
        .route("/api/settings/common/restore", post(restore))
        .route("/api/settings/fleet-confirmation", get(fleet))
        .with_state(Arc::new(Context {
            policy_dir: local::policy_dir(&home),
            home,
            host,
            owner,
            peers,
            identity: Mutex::default(),
            lock: Mutex::default(),
        }))
}
fn summarize(nodes: &[Value], attempted: bool) -> Value {
    let missing: Vec<_> = nodes
        .iter()
        .filter(|n| n["status"] != "подтвердил")
        .map(|n| &n["hostId"])
        .collect();
    let confirmed = nodes.len() - missing.len();
    let state = if nodes.is_empty() {
        "Записано"
    } else if missing.is_empty() {
        "Применено"
    } else if confirmed > 0 {
        "Применено частично"
    } else if attempted {
        "Узел недоступен"
    } else {
        "Применяется"
    };
    json!({"confirmed":confirmed,"total":nodes.len(),"unconfirmed":missing,"state":state})
}
async fn view(c: &C, distribute: bool) -> Reply {
    let binding = mesh::Mesh::load(&c.home);
    common_view(c, distribute, |host, tool, args| {
        mesh::status(&binding, host, tool, args)
    })
    .await
}

async fn common_view<'a, F, Fut>(c: &'a C, distribute: bool, request: F) -> Reply
where
    F: Fn(&'a str, &'static str, Value) -> Fut + Sync,
    Fut: Future<Output = Option<Value>> + Send,
{
    let role = match &c.owner {
        None => "none",
        Some(h) if h == &c.host => "owner",
        _ => "member",
    };
    let document = local::document(c, role).map_err(|_| {
        fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Ошибка чтения общих настроек.",
        )
    })?;
    let revision = &document["revision"];
    let request = &request;
    let mut nodes = vec![];
    let mut excluded = vec![];
    if c.owner.is_some() {
        for (host, status) in join_all(c.peers.iter().map(|host| async move {
            let mut status = request(host, "common_settings_status", json!({})).await;
            if distribute
                && revision.is_string()
                && status
                    .as_ref()
                    .is_some_and(|s| s["optIn"] == true && &s["appliedRevision"] != revision)
            {
                status =
                    request(host, "common_settings_notice", json!({"revision":revision})).await;
            }
            (host, status)
        }))
        .await
        {
            let reachable = status.is_some();
            let s = status.unwrap_or(Value::Null);
            if s["optIn"] == false {
                excluded.push(host);
                continue;
            }
            let holds = revision.is_string() && &s["appliedRevision"] == revision;
            let (fact, label) = if !reachable {
                ("недоступна", "не подтвердил")
            } else if holds {
                ("применена", "подтвердил")
            } else if s["appliedRevision"].is_null() {
                ("не применена", "не подтвердил")
            } else {
                ("расходится", "расходится")
            };
            nodes.push(json!({"hostId":host,"optIn":s["optIn"],"reachable":reachable,"fact":fact,"status":label,"appliedRevision":s["appliedRevision"],"confirmedAt":s["appliedAt"],"reason":(!reachable).then_some("Нода не ответила."),"conflicts":local::conflicts(&s["conflicts"]),"checkedAt":now(),"stale":false}));
        }
    }
    let mut v = summarize(&nodes, true);
    let unreachable: Vec<_> = nodes
        .iter()
        .filter(|n| n["reachable"] == false)
        .map(|n| &n["hostId"])
        .collect();
    v.as_object_mut().unwrap().extend(json!({"ok":c.owner.is_some(),"owner":c.owner,"role":role,"document":document,"revision":revision,"createdAt":document["createdAt"],"nodes":nodes,"notParticipating":excluded,"unreachable":unreachable,"attempted":c.owner.is_some(),"checkedAt":now()}).as_object().unwrap().clone());
    if c.owner.is_none() {
        v["error"] = json!("Общие настройки флота не настроены на этой ноде.")
    }
    Ok(Json(v))
}
async fn read(State(c): State<C>) -> Reply {
    view(&c, false).await
}
async fn sync(State(c): State<C>) -> Reply {
    view(&c, true).await
}
async fn opt(State(c): State<C>, body: Bytes) -> Reply {
    mutate(c, body, true).await
}
async fn restore(State(c): State<C>, body: Bytes) -> Reply {
    mutate(c, body, false).await
}
async fn mutate(c: C, body: Bytes, opt: bool) -> Reply {
    if c.owner.is_none() {
        return Err(fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "Общие настройки флота не настроены на этой ноде.",
        ));
    }
    let body: Value = if !opt && body.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&body)
            .map_err(|_| fail(StatusCode::BAD_REQUEST, "Некорректное тело запроса."))?
    };
    let enabled = body["enabled"].as_bool();
    if opt && enabled.is_none() {
        return Err(fail(StatusCode::BAD_REQUEST, "enabled must be a boolean"));
    }
    let target = body["hostId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&c.host);
    let (field, result) = if target != c.host {
        if !c.peers.iter().any(|s| s == target) {
            return Err(fail(StatusCode::NOT_FOUND, "Нода не найдена во флоте."));
        }
        let (tool, args) = if opt {
            ("common_settings_opt_in", json!({"enabled":enabled}))
        } else {
            ("common_settings_restore", json!({}))
        };
        let s = mesh::status(&mesh::Mesh::load(&c.home), target, tool, args)
            .await
            .ok_or_else(|| fail(StatusCode::BAD_GATEWAY, "Нода не ответила."))?;
        (
            "node",
            json!({"hostId":target,"role":s["role"],"optIn":s["optIn"],"appliedRevision":s["appliedRevision"],"appliedAt":s["appliedAt"],"conflicts":local::conflicts(&s["conflicts"])}),
        )
    } else {
        let result = local::mutate(&c, if opt { enabled } else { None }).map_err(|_| {
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Не удалось сохранить общие настройки.",
            )
        })?;
        ("restored", result)
    };
    let Json(mut v) = view(&c, false).await?;
    if !result.is_null() {
        v[field] = result
    }
    Ok(Json(v))
}
async fn fleet(State(c): State<C>) -> Reply {
    let dir = &c.policy_dir;
    let checked = now();
    let ledger = local::json_file(&dir.join("fleet-policy-revisions.json")).unwrap_or_default();
    let policy = std::fs::read(dir.join("automation-launch-policy.json"));
    let (desired, valid) = match policy {
        Ok(raw) => (
            Some(format!("\"{}\"", &digest(&raw)[..32])),
            serde_json::from_slice::<Value>(&raw).is_ok_and(|v| local::valid_policy(&v)),
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Some("\"absent\"".into()), true),
        _ => (None, false),
    };
    let mut nodes = vec![];
    let mut updates = vec![];
    if desired.is_some() {
        nodes.push(json!({"hostId":c.host,"status":if valid{"подтвердил"}else{"не подтвердил"},"appliedRevision":desired,"confirmedAt":checked,"reason":null}));
        let binding = mesh::Mesh::load(&c.home);
        let mesh = &binding;
        for (host, answer) in
            join_all(c.peers.iter().map(|h| async move {
                (h, mesh::call(mesh, h, "fleet_node_info", json!({})).await)
            }))
            .await
        {
            let policy = answer.as_ref().map(|a| &a["launchPolicy"]);
            let rev = policy.and_then(|p| p["appliedRevision"].as_str());
            let fresh = rev.is_some()
                && policy.is_some_and(|p| p["kind"] == "valid" || p["kind"] == "absent");
            if let Some(r) = rev.filter(|_| fresh) {
                updates.push((host.as_str(), r.to_owned()));
            }
            let known = &ledger[host.as_str()];
            nodes.push(json!({"hostId":host,"status":if !fresh{"не подтвердил"}else if rev==desired.as_deref(){"подтвердил"}else{"расходится"},"appliedRevision":rev.or(known["appliedRevision"].as_str()),"confirmedAt":if fresh{Some(checked.as_str())}else{known["at"].as_str()},"reason":(!fresh).then_some("Нода не подтвердила версию политики.")}));
        }
    } else if let Some(entries) = ledger.as_object() {
        for (host, e) in entries {
            nodes.push(json!({"hostId":host,"status":"не подтвердил","appliedRevision":e["appliedRevision"],"confirmedAt":e["at"],"reason":"Известно только последнее подтверждение."}))
        }
    }
    if !updates.is_empty() {
        let _guard = c
            .lock
            .lock()
            .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "Ошибка журнала флота."))?;
        let path = dir.join("fleet-policy-revisions.json");
        let mut current = local::optional(&path, json!({})).map_err(|_| {
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Не удалось прочитать журнал флота.",
            )
        })?;
        if !current.is_object() {
            return Err(fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Некорректный журнал флота.",
            ));
        }
        for (host, revision) in updates {
            if current[host]["at"]
                .as_str()
                .is_none_or(|t| t <= checked.as_str())
            {
                current[host] = json!({"appliedRevision":revision,"at":checked});
            }
        }
        local::write(&path, current.to_string().as_bytes()).map_err(|_| {
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Не удалось сохранить журнал флота.",
            )
        })?;
    }
    let mut v = summarize(&nodes, desired.is_some());
    v.as_object_mut().unwrap().extend(json!({"ok":desired.is_some(),"desiredRevision":desired,"nodes":nodes,"checkedAt":checked,"source":if desired.is_some(){"живой опрос флота"}else{"последнее известное подтверждение"}}).as_object().unwrap().clone());
    Ok(Json(v))
}
