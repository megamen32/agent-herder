//! HTTP of the owner notices, inside the owner-only cabinet router:
//! the page «Вопросы» (both kinds), the settings, «Не моя», a chosen way to
//! continue a finished session, and the summary from another thread.
use super::{super::{error, Error, Panel}, lock, views, Notices};
use axum::{extract::State, http::StatusCode, routing::{get, post}, Json, Router};
use herder::application::owner_notices::{
    finished::Extra,
    model::{Choice, Kind, Settings, State as NoticeState, Whose},
    page,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Clone)]
pub(crate) struct Notified {
    pub panel: Panel,
    pub notices: Option<Arc<Notices>>,
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn unavailable() -> Error {
    error(StatusCode::SERVICE_UNAVAILABLE, "owner_notices_unavailable")
}
fn notices(state: &Notified) -> Result<Arc<Notices>, Error> {
    state.notices.clone().ok_or_else(unavailable)
}

/// Both kinds for the page: open questions, «Закончили» of the last 24
/// hours with their options and a link into the session, «Другие сессии».
async fn read(State(state): State<Notified>) -> Result<Json<Value>, Error> {
    let notices = notices(&state)?;
    let data = lock(&notices.store).data().clone();
    let mut page = page(&data.notices, now());
    // «Моя» uses the same durable session label as the session list.
    use crate::panel::actions::labels;
    let key = |n: &herder::application::owner_notices::Notice| {
        let (host, harness, id) = views::session_target(&n.session)?;
        Some(labels::address_key(&host, &harness, &id))
    };
    let keys: Vec<String> = page.questions.iter().filter(|n| n.whose == Whose::Unknown).filter_map(key).collect();
    if let Some(dir) = labels::default_directory().filter(|_| !keys.is_empty()) {
        let choices = tokio::task::spawn_blocking(move || labels::choices(&dir, &keys))
            .await.unwrap_or_default();
        for n in page.questions.iter_mut().filter(|n| n.whose == Whose::Unknown) {
            if key(n).and_then(|k| choices.get(&k).copied()) == Some(herder::application::started_by::By::Owner) {
                n.whose = Whose::Owner;
            }
        }
    }
    let with_target = |list: &[herder::application::owner_notices::Notice]| -> Vec<Value> {
        list.iter()
            .map(|n| {
                let mut v = json!(n);
                if let Some((host, harness, id)) = views::session_target(&n.session) {
                    v["target"] = json!({"hostId":host,"harness":harness,"sessionId":id});
                }
                v
            })
            .collect()
    };
    Ok(Json(json!({
        "questions": with_target(&page.questions),
        "finished": with_target(&page.finished),
        "other": with_target(&page.other),
        "settings": notices.settings(),
    })))
}

async fn settings_get(State(state): State<Notified>) -> Result<Json<Settings>, Error> {
    Ok(Json(notices(&state)?.settings()))
}

async fn settings_set(State(state): State<Notified>, Json(settings): Json<Settings>) -> Result<Json<Settings>, Error> {
    let notices = notices(&state)?;
    if settings.agent_minutes > 7 * 24 * 60 || settings.quiet_minutes > 24 * 60 || settings.finished_without.len() > 64
        || settings.extra_wait_seconds > 3600
    {
        return Err(error(StatusCode::BAD_REQUEST, "invalid_owner_notice_settings"));
    }
    notices.save_settings(&settings).map_err(|_| unavailable())?;
    Ok(Json(settings))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ById {
    id: String,
}

/// «Не моя»: the session of this notice is silent for good. The page also
/// stores the choice on the session (the same as the session list's).
async fn silence(State(state): State<Notified>, Json(body): Json<ById>) -> Result<Json<Value>, Error> {
    let notices = notices(&state)?;
    let mut store = lock(&notices.store);
    let session = store
        .notice(&body.id)
        .map(|n| n.session.clone())
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "unknown_notice"))?;
    store.silence(&session).map_err(|_| unavailable())?;
    Ok(Json(json!({"ok":true})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choose {
    id: String,
    index: usize,
}

#[derive(Debug, PartialEq, Eq)]
enum ChoiceReceipt {
    Absent,
    Accepted,
    Unconfirmed,
}

fn choice_receipt(value: &Value) -> ChoiceReceipt {
    match (value["complete"].as_bool(), value["found"].as_bool(), value["state"].as_str()) {
        (Some(true), Some(false), _) => ChoiceReceipt::Absent,
        (Some(true), Some(true), Some("admitted" | "confirmed")) => ChoiceReceipt::Accepted,
        _ => ChoiceReceipt::Unconfirmed,
    }
}

/// Keep one stable choice, checking its delivery receipt before any replay.
async fn choose(State(state): State<Notified>, Json(body): Json<Choose>) -> Result<Json<Value>, Error> {
    static CHOOSING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _choosing = CHOOSING.lock().await;
    let notices = notices(&state)?;
    let notice = lock(&notices.store).notice(&body.id).cloned()
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "unknown_notice"))?;
    let choice: Choice = match notice.options.get(body.index) {
        Some(choice) if notice.kind == Kind::Finished
            && (notice.chosen == Some(body.index) || notice.state == NoticeState::Open) => choice.clone(),
        _ => return Ok(Json(json!({"ok":false,"status":"already_closed"}))),
    };
    let (host, harness, id) = views::session_target(&notice.session).ok_or_else(|| error(StatusCode::CONFLICT, "no_session"))?;
    let (panel, target) = state.panel.target(&harness, Some(host.as_str()), &id).await?;
    let request_key = format!("{}:{}", body.id, body.index);
    if notice.chosen.is_some() {
        let receipt = panel.call("deliver_receipt", json!({
            "session_ref":target["session_ref"],"request_key":request_key,
        })).await?;
        match choice_receipt(&receipt) {
            ChoiceReceipt::Accepted => return Ok(Json(json!({"ok":true,"status":"answered","receipt":receipt}))),
            ChoiceReceipt::Unconfirmed => return Ok(Json(json!({"ok":false,"status":"unconfirmed","receipt":receipt}))),
            ChoiceReceipt::Absent => {}
        }
    } else if lock(&notices.store).choose(&body.id, body.index).map_err(|_| unavailable())?.is_none() {
        return Ok(Json(json!({"ok":false,"status":"already_closed"})));
    }
    let result = panel.call("deliver_message", json!({
        "session_ref": target["session_ref"], "message": choice.text,
        "request_key": request_key, "mode": "queue",
    })).await?;
    Ok(Json(json!({"ok":true,"status":"answered","receipt":result})))
}

#[test]
fn a_chosen_option_can_retry_only_when_its_receipt_is_proven_absent() {
    for (receipt, expected) in [
        (json!({"complete":true,"found":false}), ChoiceReceipt::Absent),
        (json!({"complete":true,"found":true,"state":"confirmed"}), ChoiceReceipt::Accepted),
        (json!({"complete":true,"found":true,"state":"admitted"}), ChoiceReceipt::Accepted),
        (json!({"complete":true,"found":true,"state":"unknown"}), ChoiceReceipt::Unconfirmed),
        (json!({"complete":false,"found":false}), ChoiceReceipt::Unconfirmed),
        (Value::Null, ChoiceReceipt::Unconfirmed),
    ] { assert_eq!(choice_receipt(&receipt), expected); }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ExtraBody {
    host_id: String,
    harness: String,
    session_id: String,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    options: Vec<Choice>,
}

/// From the thread «Подсказывать, как продолжить сессию»: replaces the line
/// of the next end notice of that session and adds the options.
async fn extra(State(state): State<Notified>, Json(body): Json<ExtraBody>) -> Result<Json<Value>, Error> {
    let notices = notices(&state)?;
    if body.options.len() > 8 || body.summary.as_ref().is_some_and(|s| s.len() > 4096)
        || body.options.iter().any(|o| o.label.len() > 200 || o.text.len() > 8192)
    {
        return Err(error(StatusCode::BAD_REQUEST, "invalid_extra"));
    }
    let token = views::session_token(&body.host_id, &body.harness, &body.session_id);
    notices.set_extra(token, Extra { summary: body.summary, options: body.options });
    Ok(Json(json!({"ok":true})))
}

pub(crate) fn routes(state: Notified) -> Router {
    Router::new()
        .route("/api/owner-notices", get(read))
        .route("/api/owner-notices/settings", get(settings_get).post(settings_set))
        .route("/api/owner-notices/silence", post(silence))
        .route("/api/owner-notices/choose", post(choose))
        .route("/api/owner-notices/extra", post(extra))
        .with_state(state)
}
