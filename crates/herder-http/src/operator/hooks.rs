mod parts;
pub(super) mod store;
mod timeouts;
use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{ConnectInfo, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};
const KINDS: [&str; 5] = [
    "Stop",
    "PreToolUse",
    "PostToolUse",
    "SessionStart",
    "UserPromptSubmit",
];
struct Context {
    home: PathBuf,
    host: String,
    dir: PathBuf,
    activity: Mutex<Activity>,
}
#[derive(Default)]
struct Activity {
    document: Option<Value>,
    flushed: Option<Instant>,
}
type C = Arc<Context>;
pub(super) fn routes(home: PathBuf, host: String) -> Router {
    let dir = std::env::var("AGENT_HERDER_AUTOPILOT_STATE_DIR")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state/agent-herder/autopilot-live"));
    Router::new()
        .route("/api/hooks", get(panel))
        .route("/api/hooks/parts", get(parts::read))
        .route("/api/hooks/parts/{id}", post(parts::set))
        .route("/api/hooks/prohibitions", get(read).post(change))
        .route("/api/hooks/activity", post(record))
        .with_state(Arc::new(Context {
            home,
            host,
            dir,
            activity: Mutex::default(),
        }))
}
fn success(v: Value) -> Response {
    let tag = v["etag"].as_str().unwrap().to_owned();
    (
        [("etag", tag.as_str()), ("cache-control", "no-store")],
        Json(v),
    )
        .into_response()
}
fn error(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"ok":false,"error":msg}))).into_response()
}
fn now() -> String {
    chrono::DateTime::<chrono::Utc>::from(SystemTime::now())
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
fn has(v: &Value, k: &str) -> bool {
    v.as_array().is_some_and(|a| a.iter().any(|v| v == k))
}
async fn read(State(c): State<C>, Query(q): Query<HashMap<String, String>>) -> Response {
    let (s, reason) = store::state(&c.dir);
    let enabled = reason.is_none() && s["hooksEnabled"] == true;
    let k = q.get("kind").map(|s| s.trim()).unwrap_or("");
    let active = enabled && !has(&s["inactiveHooks"], k);
    let disabled: Vec<_> = KINDS
        .into_iter()
        .filter(|k| has(&s["inactiveHooks"], k) || has(&s["disabledHooks"], k))
        .collect();
    let mut v = json!({"ok":true,"known":reason.is_none(),"hooksEnabled":enabled,"active":active,"prohibitionsEnabled":active&&s["prohibitionsEnabled"]==true&&!disabled.contains(&k),"disabledHooks":disabled,"etag":store::etag(&s)});
    if let Some(r) = reason {
        v["reason"] = json!(r)
    }
    success(v)
}
fn view(c: &C) -> Value {
    let (mut s, reason) = store::state(&c.dir);
    let known = reason.is_none();
    let tag = store::etag(&s);
    let activity = c
        .activity
        .lock()
        .unwrap()
        .document
        .get_or_insert_with(|| store::activity(&c.dir))
        .clone();
    let mut hooks: Vec<Value> = serde_json::from_str(include_str!("hooks/catalog.json")).unwrap();
    for h in &mut hooks {
        let k = h["kind"].as_str().unwrap().to_owned();
        h["state"] = json!(if !known {
            "неизвестно"
        } else if s["hooksEnabled"] != true || has(&s["inactiveHooks"], &k) {
            "не выполняется"
        } else if h["canProhibit"] == true
            && s["prohibitionsEnabled"] == true
            && !has(&s["disabledHooks"], &k)
        {
            "выполняется, может запрещать"
        } else {
            "выполняется, не запрещает"
        });
        if let Some(time) = activity["lastFired"].get(&k) {
            h["lastFiredAt"] = time.clone();
        }
        if let Some(refusal) = activity["lastRefusal"].get(&k) {
            h["lastRefusal"] = refusal.clone();
            h["lastRefusal"]["link"] = json!(hook_session_link(refusal));
        }
    }
    s.as_object_mut().unwrap().remove("version");
    s["etag"] = json!(tag);
    s["ok"] = json!(true);
    s["known"] = json!(known);
    if let Some(r) = reason {
        s["reason"] = json!(r)
    }
    s["hooks"] = json!(hooks);
    s["audit"] = json!(store::audit(&c.dir));
    s["timeouts"] = timeouts::contracts(&c.home);
    use herder::application::harness_hook::settings;
    s["plugin"] = settings::panel(&settings::directory(&c.home));
    s
}
async fn panel(State(c): State<C>) -> Response {
    success(view(&c))
}
fn gates(s: &Value) -> Value {
    json!({"hooksEnabled":s["hooksEnabled"],"prohibitionsEnabled":s["prohibitionsEnabled"],"inactiveHooks":s["inactiveHooks"],"disabledHooks":s["disabledHooks"]})
}
async fn change(
    State(c): State<C>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let owner = if headers.contains_key("origin") {
        super::same_origin(&headers)
    } else {
        peer.is_some_and(|Extension(ConnectInfo(p))| p.ip().to_canonical().is_loopback())
    };
    if !owner {
        return error(
            StatusCode::FORBIDDEN,
            "Запреты хуков меняет только владелец панели.",
        );
    }
    let Ok(b) = serde_json::from_slice::<Value>(&body) else {
        return error(StatusCode::BAD_REQUEST, "Некорректное тело запроса");
    };
    if b["source"] != "owner" {
        return error(
            StatusCode::FORBIDDEN,
            "Автоматический путь не может изменить запреты хуков: состояние меняет только явное действие владельца.",
        );
    }
    for k in ["disabledHooks", "inactiveHooks"] {
        if b.get(k).is_some_and(|v| store::kinds(v).is_none()) {
            return error(
                StatusCode::BAD_REQUEST,
                &format!("Такого хука нет. Доступны: {}.", KINDS.join(", ")),
            );
        }
    }
    let Ok(_lock) = store::lock(&c.dir).await else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Файл состояния занят или недоступен",
        );
    };
    let (mut s, _) = store::state(&c.dir);
    let tag = store::etag(&s);
    if let Some(m) = headers
        .get("if-match")
        .and_then(|h| h.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && m.trim_start_matches("W/").trim_matches('"') != tag.trim_matches('"')
    {
        return (StatusCode::PRECONDITION_FAILED,Json(json!({"ok":false,"error":"Состояние запретов хуков изменилось в другой вкладке. Обновите раздел и повторите.","current":{"etag":tag}}))).into_response();
    }
    let before = gates(&s);
    for k in ["hooksEnabled", "prohibitionsEnabled"] {
        if b[k].is_boolean() {
            s[k] = b[k].clone()
        }
    }
    for k in ["disabledHooks", "inactiveHooks"] {
        if let Some(v) = store::kinds(&b[k]) {
            s[k] = v
        }
    }
    let after = gates(&s);
    let changed = before != after;
    if changed {
        s["changedAt"] = json!(now());
        s["changedBy"] = json!(
            b["actor"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("owner")
        );
        if let Some(r) = b["reason"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            s["reason"] = json!(r)
        }
        if store::save(&c.dir, store::FILE, &s).is_err() {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Не удалось сохранить состояние хуков",
            );
        }
        store::append(
            &c.dir,
            &json!({"at":s["changedAt"],"actor":s["changedBy"],"before":before,"after":after,"reason":s["reason"]}),
        );
    }
    let mut v = view(&c);
    v["changed"] = json!(changed);
    success(v)
}
async fn record(State(c): State<C>, body: Bytes) -> Response {
    let Ok(b) = serde_json::from_slice::<Value>(&body) else {
        return error(StatusCode::BAD_REQUEST, "Некорректное тело запроса");
    };
    let k = b["hook"].as_str().unwrap_or("");
    if !KINDS.contains(&k) {
        return (StatusCode::BAD_REQUEST, Json(json!({"ok":false}))).into_response();
    }
    let mut a = c.activity.lock().unwrap();
    let refused = b["outcome"] == "refused";
    let flush = refused
        || a.flushed
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(30));
    let d = a.document.get_or_insert_with(|| store::activity(&c.dir));
    let at = b["at"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(now);
    d["lastFired"][k] = json!(at);
    if refused {
        let mut r = json!({"at":at,"reason":b["reason"].as_str().filter(|s|!s.is_empty()).unwrap_or("причина не названа")});
        for key in ["sessionId", "harness", "hostId"] {
            if b[key].as_str().is_some_and(|s| !s.is_empty()) {
                r[key] = b[key].clone()
            }
        }
        d["lastRefusal"][k] = r
    }
    if flush {
        if store::save(&c.dir, store::ACTIVITY, d).is_err() {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Не удалось сохранить активность хуков",
            );
        }
        a.flushed = Some(Instant::now())
    }
    Json(json!({"ok":true})).into_response()
}


fn hook_session_link(refusal: &Value) -> Option<herder::session_link::SessionLink> {
    use herder::session_link::{SessionRoute, session_link};
    let id = refusal["sessionId"].as_str()?;
    session_link("", refusal["harness"].as_str()?, id,
        SessionRoute::Native { id, host: refusal["hostId"].as_str() })
}

#[cfg(test)]
#[test]
fn refusal_session_is_a_link_when_both_parts_are_known() {
    let refusal = json!({"sessionId":"thread","harness":"codex","hostId":"machine"});
    let link = hook_session_link(&refusal).unwrap();
    assert_eq!(link.label, "codex/thread");
    assert_eq!(link.url, "/#/session/codex%3Athread?hostId=machine");
    assert!(hook_session_link(&json!({"sessionId":"thread"})).is_none());
}
