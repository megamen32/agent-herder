//! Optional Telegram rendering for the channel-agnostic owner-notices source.
//! Delivery policy stays in `owner_notices`; this module only renders and
//! validates owner actions. It never invents a notice or sends private text.
use super::legacy_session::{Target, target};
use herder::{application::coordination::owner_notices::{Notice, NoticeKind, NoticeState},
    session_link::SessionLink};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Button {
    pub text: String,
    pub callback_data: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Rendered {
    pub text: String,
    pub buttons: Vec<Button>,
    pub secret: bool,
    pub session: Option<herder::session_link::SessionLink>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Callback {
    Ignored,
    Answer { value: String },
    Closed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CallbackDelivery {
    Edit,
    AlreadyAnswered,
}

pub(super) fn callback_delivery(answered: bool) -> CallbackDelivery {
    if answered {
        CallbackDelivery::Edit
    } else {
        CallbackDelivery::AlreadyAnswered
    }
}

#[derive(Default, Deserialize)]
struct Body {
    #[serde(default)]
    who: String,
    #[serde(default)]
    question: String,
    #[serde(default)]
    options: Vec<String>,
    #[serde(default)]
    secret: bool,
    #[serde(default)]
    title: String,
    #[serde(default)]
    session: String,
    #[serde(default)]
    link: String,
}

fn body(notice: &Notice) -> Body {
    serde_json::from_str(&notice.body).unwrap_or_else(|_| Body {
        question: notice.body.clone(),
        ..Body::default()
    })
}

fn key(id: &str) -> String {
    let digest = Sha256::digest(id.as_bytes());
    digest[..10].iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) fn callback_data(id: &str, option: usize) -> String {
    format!("on:{}:{option}", key(id))
}

fn title_is_context(title: &str, body: &Body) -> bool {
    !title.is_empty() && title != body.session && title != body.link
}

fn notice_target(notice: &Notice, base: &str) -> Option<Target> {
    if notice.state != NoticeState::Open { return None }
    let body = body(notice);
    if body.secret { return None }
    target(base, &body.session, &body.link)
}

fn render_notice(notice: &Notice, session: Option<SessionLink>) -> Option<Rendered> {
    if notice.state != NoticeState::Open {
        return None;
    }
    let body = body(notice);
    match notice.kind {
        NoticeKind::Question => {
            let secret = body.secret;
            let text = if secret {
                "Вопрос ждёт ответа. Откройте его в панели Agent Herder.".to_owned()
            } else if !title_is_context(&body.who, &body) {
                body.question
            } else {
                format!("{}: {}", body.who, body.question)
            };
            let buttons = if secret {
                Vec::new()
            } else {
                body.options
                    .iter()
                    .enumerate()
                    .map(|(i, text)| Button {
                        text: text.clone(),
                        callback_data: callback_data(&notice.id, i),
                    })
                    .collect()
            };
            Some(Rendered {
                text,
                buttons,
                secret,
                session: if secret { None } else { session },
            })
        }
        NoticeKind::FinishedSession => {
            let mut text = if !title_is_context(&body.title, &body) {
                "Сессия завершена.".to_owned()
            } else {
                body.title
            };
            if !body.question.is_empty() {
                text.push('\n');
                text.push_str(&body.question);
            }
            Some(Rendered {
                text,
                buttons: Vec::new(),
                secret: false,
                session,
            })
        }
    }
}

pub(super) fn resolve_callback(notice: &Notice, owner: i64, from: i64, data: &str) -> Callback {
    if owner != from || notice.state != NoticeState::Open {
        return Callback::Ignored;
    }
    let Some(rest) = data.strip_prefix("on:") else {
        return Callback::Ignored;
    };
    let Some((digest, index)) = rest.split_once(':') else {
        return Callback::Ignored;
    };
    if digest != key(&notice.id) {
        return Callback::Ignored;
    }
    let Ok(index) = index.parse::<usize>() else {
        return Callback::Ignored;
    };
    let body = body(notice);
    body.options
        .get(index)
        .cloned()
        .map_or(Callback::Ignored, |value| Callback::Answer { value })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn render(notice: &Notice) -> Option<Rendered> {
        let session = match notice_target(notice, herder::session_link::DEFAULT_PUBLIC_BASE) {
            Some(Target::Native(link)) => Some(link),
            _ => None,
        };
        render_notice(notice, session)
    }
    fn question(body: &str) -> Notice {
        Notice {
            id: "q-1".into(),
            kind: NoticeKind::Question,
            body: body.into(),
            state: NoticeState::Open,
        }
    }
    #[test]
    fn question_render_has_russian_prompt_and_short_callbacks() {
        let rendered = render(&question(
            r#"{"who":"Оля","question":"Какой цвет?","options":["Синий","Красный"]}"#,
        ))
        .unwrap();
        assert_eq!(rendered.text, "Оля: Какой цвет?");
        assert_eq!(rendered.buttons.len(), 2);
        assert!(rendered
            .buttons
            .iter()
            .all(|button| button.callback_data.len() <= 64));
    }
    #[test]
    fn session_button_uses_the_canonical_label_and_keeps_secret_notices_generic() {
        let rendered = render(&question(r#"{"session":"fast_agent:thread","question":"Продолжить?"}"#)).unwrap();
        let button = super::super::session_button(serde_json::json!(rendered.session)).unwrap();
        assert_eq!(button["text"], "fast_agent/thread");
        assert_eq!(button["url"], "https://agent.bezrabotnyi.com/#/session/fast_agent%3Athread");
        assert!(render(&question(r#"{"session":"fast_agent:thread","secret":true}"#)).unwrap().session.is_none());
    }

    #[test]
    fn historic_notice_uses_a_session_button_without_repeating_the_bookmark() {
        let mut notice = question(r#"{"link":"/#/session/codex%3Athread?hostId=host","title":"Human title"}"#);
        notice.kind = NoticeKind::FinishedSession;
        let rendered = render(&notice).unwrap();
        assert_eq!(rendered.text, "Human title");
        let link = rendered.session.unwrap();
        assert_eq!(link.label, "codex/thread");
        assert!(link.url.ends_with("?hostId=host"));
    }

    #[test]
    fn foreign_callback_is_ignored_and_known_choice_answers_once() {
        let notice = question(r#"{"question":"Продолжать?","options":["Да","Нет"]}"#);
        let callback = callback_data("q-1", 0);
        assert_eq!(
            resolve_callback(&notice, 7, 8, &callback),
            Callback::Ignored
        );
        assert_eq!(
            resolve_callback(&notice, 7, 7, &callback),
            Callback::Answer {
                value: "Да".into()
            }
        );
    }
    #[test]
    fn failed_concurrent_answer_does_not_edit_telegram() {
        assert_eq!(callback_delivery(false), CallbackDelivery::AlreadyAnswered);
        assert_eq!(callback_delivery(true), CallbackDelivery::Edit);
    }

    #[test]
    fn closed_or_malformed_callback_never_answers() {
        let mut notice = question(r#"{"question":"?","options":["Да"]}"#);
        notice.state = NoticeState::Answered;
        assert_eq!(
            resolve_callback(&notice, 7, 7, &callback_data("q-1", 0)),
            Callback::Ignored
        );
        notice.state = NoticeState::Open;
        assert_eq!(
            resolve_callback(&notice, 7, 7, "on:bad:0"),
            Callback::Ignored
        );
    }
}

use super::{Bot, Settings};
use herder::application::coordination::owner_notices::NoticeStore;
use serde_json::json;
use std::{io, path::PathBuf, time::Duration};
use tokio::time::sleep;

fn store_path(settings: &Settings) -> Option<PathBuf> {
    settings.notice_store.clone().filter(|_| settings.notices)
}

pub(super) async fn worker<F, R>(bot: &Bot, settings: &Settings, call: &F) -> io::Result<()>
where
    F: Fn(&'static str, Value) -> R,
    R: Future<Output = Result<Value, String>>,
{
    let Some(path) = store_path(settings) else {
        return std::future::pending().await;
    };
    let base = std::env::var("AGENT_HERDER_PUBLIC_URL")
        .unwrap_or_else(|_| herder::session_link::DEFAULT_PUBLIC_BASE.into());
    loop {
        let mut store = NoticeStore::open(&path)?;
        let notices: Vec<_> = store.notices().cloned().collect();
        for notice in notices {
            if notice.state != NoticeState::Open {
                continue;
            }
            if !store.claim_delivery(
                &notice.id,
                "telegram",
                &bot.token.split(':').next().unwrap_or("bot"),
            )? {
                continue;
            }
            let session = match notice_target(&notice, &base) {
                Some(Target::Native(link)) => Some(link),
                Some(Target::Opaque(reference)) => super::display_link(call, &reference).await,
                None => None,
            };
            let Some(rendered) = render_notice(&notice, session) else { continue };
            let mut keyboard: Vec<Vec<Value>> = rendered
                .buttons
                .iter()
                .map(|button| {
                    vec![json!({"text":button.text,"callback_data":button.callback_data})]
                })
                .collect();
            if let Some(button) = rendered.session.and_then(|link| super::session_button(json!(link))) {
                keyboard.push(vec![button]);
            }
            let mut args = json!({"chat_id":settings.owner,"text":rendered.text});
            if !keyboard.is_empty() {
                args["reply_markup"] = json!({"inline_keyboard":keyboard});
            }
            if let Err(code) = bot.call("sendMessage", args).await
                && code != super::api::UNKNOWN_OUTCOME
            {
                let _ = store.release_delivery(
                    &notice.id,
                    "telegram",
                    &bot.token.split(':').next().unwrap_or("bot"),
                )?;
            }
        }
        sleep(Duration::from_secs(settings.poll_seconds.max(1))).await;
    }
}

pub(super) async fn handle_update(
    bot: &Bot,
    settings: &Settings,
    update: &Value,
) -> io::Result<bool> {
    let Some(query) = update["callback_query"].as_object() else {
        return Ok(false);
    };
    let Some(path) = store_path(settings) else {
        return Ok(false);
    };
    let from = query
        .get("from")
        .and_then(|v| v["id"].as_i64())
        .unwrap_or_default();
    let data = query
        .get("data")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let message = query.get("message").cloned().unwrap_or_default();
    let mut store = NoticeStore::open(path)?;
    let notice = store
        .notices()
        .find(|n| data.starts_with("on:") && data.contains(key(&n.id).as_str()))
        .cloned();
    let Some(notice) = notice else {
        return Ok(false);
    };
    match resolve_callback(&notice, settings.owner, from, data) {
        Callback::Answer { value } => {
            let answered = store.answer(&notice.id)?;
            match callback_delivery(answered) {
                CallbackDelivery::Edit => {
                    let _ = bot.call("answerCallbackQuery", json!({"callback_query_id":query.get("id")})).await;
                    let _ = bot.call("editMessageText", json!({"chat_id":settings.owner,"message_id":message["message_id"],"text":format!("Ответ: {value}"),"reply_markup":{"inline_keyboard":[]}})).await;
                }
                CallbackDelivery::AlreadyAnswered => {
                    let _ = bot.call("answerCallbackQuery", json!({"callback_query_id":query.get("id"),"text":"Уже отвечено в другом месте"})).await;
                }
            }
        }
        Callback::Closed | Callback::Ignored => {
            let _ = bot.call("answerCallbackQuery", json!({"callback_query_id":query.get("id"),"text":"Уже отвечено в другом месте"})).await;
        }
    }
    Ok(true)
}
