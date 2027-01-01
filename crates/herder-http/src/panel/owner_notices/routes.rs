//! HTTP of the owner notices, inside the owner-only cabinet router:
//! the page «Вопросы» (both kinds), the settings, «Не моя», a chosen way to
//! continue a finished session, and the summary from another thread.
use super::{super::{error, Error, Panel}, lock, views, Notices};
use axum::{extract::State, http::StatusCode, routing::{get, post}, Json, Router};
use herder::application::owner_notices::{
    finished::Extra,
    model::{Choice, Settings, State as NoticeState},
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
    let page = page(&data.notices, now());
    let with_target = |list: &[herder::application::owner_notices::Notice]| -> Vec<Value> {
        list.iter()
            .map(|n| {
                let mut v = json!(n);
                v["sessionLink"] = json!(views::notice_session_link(&n.session));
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
enum DeliveryLookup {
    Missing,
    Confirmed,
    Pending,
}

fn delivery_lookup(receipt: &Value, session_ref: &str, key: &str) -> DeliveryLookup {
    if receipt["complete"] != true || receipt["session_ref"] != session_ref || receipt["request_key"] != key {
        return DeliveryLookup::Pending;
    }
    if receipt["found"] == false {
        return DeliveryLookup::Missing;
    }
    if receipt["found"] == true && receipt.get("turn_failure").is_none()
        && receipt["state"] == "confirmed"
    {
        return DeliveryLookup::Confirmed;
    }
    DeliveryLookup::Pending
}

fn confirmed_response(result: &Value) -> bool {
    matches!(result["outcome"].as_str(), Some("confirmed" | "delivered"))
        && result.get("turn_failure").is_none()
}

/// Reserve the option, then check the durable delivery before submitting the
/// same key again. An in-flight send leaves the notice open for confirmation.
async fn choose(State(state): State<Notified>, Json(body): Json<Choose>) -> Result<Json<Value>, Error> {
    let notices = notices(&state)?;
    let (choice, session, retry) = {
        let mut store = lock(&notices.store);
        let notice = store.notice(&body.id).ok_or_else(|| error(StatusCode::NOT_FOUND, "unknown_notice"))?;
        let session = notice.session.clone();
        let same = notice.chosen == Some(body.index);
        if same && notice.state == NoticeState::Answered {
            return Ok(Json(json!({"ok":true,"status":"answered"})));
        }
        if same && notice.state == NoticeState::Open && let Some(choice) = notice.options.get(body.index) {
            (choice.clone(), session, true)
        } else if let Some(choice) = store.choose(&body.id, body.index).map_err(|_| unavailable())? {
            (choice, session, false)
        } else {
            return Ok(Json(json!({"ok":false,"status":"already_closed"})));
        }
    };
    let (host, harness, id) = views::session_target(&session).ok_or_else(|| error(StatusCode::CONFLICT, "no_session"))?;
    let (panel, target) = state.panel.target(&harness, Some(host.as_str()), &id).await?;
    let session_ref = target["session_ref"].as_str().ok_or_else(|| error(StatusCode::CONFLICT, "no_session"))?;
    let key = format!("{}:{}", body.id, body.index);
    let known = if retry {
        let receipt = panel.call("deliver_receipt", json!({"session_ref":session_ref,"request_key":key})).await?;
        match delivery_lookup(&receipt, session_ref, &key) {
            DeliveryLookup::Missing => None,
            DeliveryLookup::Confirmed => Some(receipt),
            DeliveryLookup::Pending => return Ok(Json(json!({"ok":false,"status":"pending"}))),
        }
    } else {
        None
    };
    let result = if let Some(receipt) = known {
        receipt
    } else {
        let result = panel.call("deliver_message", json!({
            "session_ref": session_ref,
            "message": choice.text,
            "request_key": key,
            "mode": "queue",
        })).await?;
        if !confirmed_response(&result) {
            return Ok(Json(json!({"ok":false,"status":"pending"})));
        }
        result
    };
    lock(&notices.store).settle(&body.id, NoticeState::Answered).map_err(|_| unavailable())?;
    Ok(Json(json!({"ok":true,"status":"answered","receipt":result})))
}

#[cfg(test)]
mod choice_tests {
    use super::*;

    #[test]
    fn only_a_matching_receipt_can_confirm_or_allow_a_retry() {
        for (found, state, session, key, complete, expected) in [
            (false, "", "s", "k", true, DeliveryLookup::Missing),
            (true, "confirmed", "s", "k", true, DeliveryLookup::Confirmed),
            (true, "admitted", "s", "k", true, DeliveryLookup::Pending),
            (true, "prepared", "s", "k", true, DeliveryLookup::Pending),
            (true, "dispatching", "s", "k", true, DeliveryLookup::Pending),
            (true, "unknown", "s", "k", true, DeliveryLookup::Pending),
            (true, "rejected", "s", "k", true, DeliveryLookup::Pending),
            (false, "", "s", "other", true, DeliveryLookup::Pending),
            (false, "", "other", "k", true, DeliveryLookup::Pending),
            (false, "", "s", "k", false, DeliveryLookup::Pending),
        ] {
            let receipt = json!({"complete":complete,"found":found,"state":state,"session_ref":session,"request_key":key});
            assert_eq!(delivery_lookup(&receipt, "s", "k"), expected, "{receipt}");
        }
        let failed = json!({"complete":true,"found":true,"state":"confirmed",
            "session_ref":"s","request_key":"k","turn_failure":{"reason":"delivery_failed"}});
        assert_eq!(delivery_lookup(&failed, "s", "k"), DeliveryLookup::Pending);
    }

    #[test]
    fn only_a_confirmed_send_can_close_the_notice() {
        for (result, expected) in [
            (json!({"outcome":"confirmed"}), true),
            (json!({"outcome":"delivered"}), true),
            (json!({"outcome":"admitted"}), false),
            (json!({"outcome":"confirmed","turn_failure":{"reason":"delivery_failed"}}), false),
            (json!({}), false),
        ] {
            assert_eq!(confirmed_response(&result), expected, "{result}");
        }
    }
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
