//! The Web Push channel of the owner notices. The core plans what is due on
//! each device (`fanout::plan`); this shell claims, sends and gives a send
//! back when it fails, so a failing device or channel holds up only itself.
//! Every subscribed device gets every notice; an answer closes it on the
//! others («Уже отвечено» at the latest on a tap).
use super::{details_enabled, message::valid_question, topic, Push, Subscription, MAX_BATCH};
use crate::panel::owner_notices::{lock, Notices};
use herder::application::owner_notices::{
    fanout::{plan, Message},
    model::{Kind, Notice, Settings, UNKNOWN_MARK},
    store::Data,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(crate) const NAME: &str = "web_push";

/// The id a notice has on a device: a question keeps its own (its buttons
/// answer it); anything else gets a short safe one.
pub(super) fn push_id(id: &str) -> String {
    if valid_question(id) && !id.starts_with("finished:") {
        id.to_owned()
    } else {
        // Hex, not the base64 of `topic`: a push id allows no `_`.
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        id.hash(&mut hasher);
        format!("notice:{:016x}", hasher.finish())
    }
}

/// Only what the settings let ring: a kind turned off stands on the page.
pub(super) fn allowed(data: &Data, settings: &Settings) -> Data {
    let mut data = data.clone();
    for n in &mut data.notices {
        let on = match n.kind {
            Kind::Question => settings.questions,
            Kind::Finished => settings.finished,
        };
        if !on {
            n.ring_at = None;
        }
    }
    data
}

fn rfc3339(at: i64) -> Value {
    chrono::DateTime::from_timestamp(at, 0).map(|d| json!(d.to_rfc3339())).unwrap_or(Value::Null)
}

/// Several chats share a name: the title carries the project, the time
/// comes as `asked_at`.
pub(super) fn notice_payload(n: &Notice, details: bool) -> Value {
    let id = push_id(&n.id);
    let (mut title, body) = if details {
        let title = match &n.project {
            Some(p) if !p.is_empty() => format!("{} · {p}", n.title),
            _ => n.title.clone(),
        };
        (title, n.text.clone())
    } else {
        let body = match n.kind {
            Kind::Finished => "Сессия закончила работу.",
            Kind::Question => "Агент ждёт вашего решения.",
        };
        ("Пастух".to_owned(), body.to_owned())
    };
    let kind = match n.kind {
        Kind::Finished => "finished",
        Kind::Question => "question",
    };
    let session = details.then(|| super::super::owner_notices::views::notice_session_link(&n.session)).flatten();
    if let Some(link) = &session {
        title = if n.title == link.label || link.label.split_once('/').is_some_and(|(_, id)| n.title == id) {
            link.label.clone()
        } else {
            format!("{} · {title}", link.label)
        };
    }
    let navigate = match (&session, n.kind) {
        (Some(link), Kind::Finished) => link.url.as_str(),
        _ => n.address.as_str(),
    };
    json!({"web_push":8030,"kind":kind,"id":id,"asked_at":rfc3339(n.at),"sessionLink":session,
        "notification":{"title":title,"body":body,"navigate":navigate}})
}

/// A question rings with the inbox's own message (its buttons); an unknown
/// session's question carries the mark.
pub(super) fn question_payload(n: &Notice, inbox: Option<&Value>, details: bool) -> Value {
    let mut payload = inbox.cloned().unwrap_or_else(|| notice_payload(n, details));
    if let Some(link) = details.then(|| super::super::owner_notices::views::notice_session_link(&n.session)).flatten()
        && inbox.is_some()
    {
        let title = payload["notification"]["title"].as_str().unwrap_or_default();
        payload["notification"]["title"] = json!(if title == link.label || link.label.split_once('/').is_some_and(|(_, id)| title == id) {
            link.label.clone()
        } else {
            format!("{} · {title}", link.label)
        });
        payload["sessionLink"] = json!(link);
    }
    if details && n.text.starts_with(UNKNOWN_MARK) {
        let body = payload["notification"]["body"].as_str().unwrap_or("").to_owned();
        if !body.starts_with(UNKNOWN_MARK) {
            payload["notification"]["body"] = json!(format!("{UNKNOWN_MARK}. {body}"));
        }
    }
    payload
}

/// Takes the notice off the device. No `web_push` key: a declarative
/// browser must not show it, the service worker closes the shown one.
pub(super) fn close_payload(id: &str) -> Value {
    json!({"kind":"close","id":push_id(id)})
}

/// Safari takes the permission away after a few pushes that show nothing, so
/// an Apple device keeps the notice; a tap there says «Уже отвечено».
fn silent_push_allowed(endpoint: &str) -> bool {
    reqwest::Url::parse(endpoint)
        .ok()
        .and_then(|u| u.host_str().map(|h| !h.ends_with("push.apple.com")))
        .unwrap_or(false)
}

/// One round of the channel. `inbox` holds the messages of this look's
/// questions by id.
pub(super) async fn deliver(push: &Push, notices: &Notices, subs: &[Subscription], inbox: &BTreeMap<String, Value>, now: i64) {
    let settings = notices.settings();
    let devices: Vec<String> = subs.iter().map(|s| topic(&s.endpoint)).collect();
    let sends = plan(&allowed(lock(&notices.store).data(), &settings), NAME, &devices, &settings, now);
    let details = details_enabled();
    let mut sent = 0;
    for send in sends {
        if sent >= MAX_BATCH {
            return;
        }
        let Some(sub) = subs.iter().find(|s| topic(&s.endpoint) == send.device) else { continue };
        if !lock(&notices.store).claim(&send.key).unwrap_or(false) {
            continue;
        }
        let outcome = match &send.message {
            Message::Ring(n) => ring(push, sub, n, inbox, details, now).await,
            Message::Close { .. } if !silent_push_allowed(&sub.endpoint) => None,
            Message::Close { id } => Some(push.deliver(sub, &push_id(id), &close_payload(id)).await),
        };
        if outcome.is_some() {
            sent += 1;
        }
        if outcome == Some(false) || outcome.is_none() && waiting(push, sub, send.message.clone()) {
            let _ = lock(&notices.store).release(&send.key);
        }
    }
}

/// A question whose earlier try on this device is still due later: give
/// the send back so it goes out then.
fn waiting(push: &Push, sub: &Subscription, message: Message) -> bool {
    let Message::Ring(n) = message else { return false };
    n.kind == Kind::Question
        && push.store.lock().ok().and_then(|s| s.waiting(&push.owner, &sub.endpoint, &n.id).ok()).unwrap_or(false)
}

/// `None`: nothing to send on this device (it subscribed later, or it heard
/// this question before); otherwise whether the push service took it.
async fn ring(push: &Push, sub: &Subscription, n: &Notice, inbox: &BTreeMap<String, Value>, details: bool, now: i64) -> Option<bool> {
    match n.kind {
        Kind::Question => {
            // The device's own memory: a question older than the device, or
            // one it heard before this source existed, never rings again.
            let claimed = push.store.lock().ok().and_then(|s| s.claim(&push.owner, &sub.endpoint, &n.id, now).ok()).unwrap_or(false);
            if !claimed {
                return None;
            }
            Some(push.deliver(sub, &n.id, &question_payload(n, inbox.get(&n.id), details)).await)
        }
        Kind::Finished => {
            let since = push.store.lock().ok().and_then(|s| s.since(&sub.endpoint).ok()).flatten().unwrap_or(0);
            if n.at < since {
                return None;
            }
            Some(push.deliver(sub, &push_id(&n.id), &notice_payload(n, details)).await)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use herder::application::owner_notices::model::{State, Whose};

    fn notice(id: &str, kind: Kind, text: &str) -> Notice {
        Notice {
            id: id.into(), kind, session: "s".into(), title: "Release review".into(), text: text.into(),
            address: "/questions?notice=x".into(), at: 1_798_527_600, state: State::Open, whose: Whose::Owner,
            project: Some("agent-herder".into()), ring_at: Some(0), options: vec![], chosen: None,
        }
    }

    #[test]
    fn silent_push_allowed_table() {
        for (endpoint, want) in [
            ("https://fcm.googleapis.com/fcm/send/x", true),
            ("https://updates.push.services.mozilla.com/wpush/v2/x", true),
            ("https://web.push.apple.com/x", false),
            ("https://api.push.apple.com/x", false),
            ("nonsense", false),
        ] {
            assert_eq!(silent_push_allowed(endpoint), want, "{endpoint}");
        }
    }

    #[test]
    fn payload_table() {
        let finished = notice("finished:s7b:1798527600", Kind::Finished, "Merged the PR.");
        let p = notice_payload(&finished, true);
        assert_eq!(p["notification"]["title"], "Release review · agent-herder");
        assert_eq!(p["notification"]["body"], "Merged the PR.");
        assert_eq!(p["kind"], "finished");
        assert!(p["id"].as_str().unwrap().starts_with("notice:"));
        assert!(valid_question(p["id"].as_str().unwrap()));
        assert_eq!(p["asked_at"], "2026-12-29T07:00:00+00:00");
        let quiet = notice_payload(&finished, false);
        assert_eq!(quiet["notification"]["title"], "Пастух");
        let unknown = notice("codex:abc", Kind::Question, &format!("{UNKNOWN_MARK}. Release?"));
        let inbox = json!({"web_push":8030,"id":"codex:abc","notification":{"title":"T","body":"Release?"}});
        assert_eq!(question_payload(&unknown, Some(&inbox), true)["notification"]["body"], format!("{UNKNOWN_MARK}. Release?"));
        assert_eq!(push_id("codex:abc"), "codex:abc");
        let close = close_payload("codex:abc");
        assert_eq!(close, json!({"kind":"close","id":"codex:abc"}));
        assert!(close.get("web_push").is_none());
        assert_eq!(close_payload(&finished.id)["id"], p["id"], "a close finds the ring by the same id");
    }

    #[test]
    fn phone_details_link_the_session_without_exposing_it_in_private_mode() {
        let mut done = notice("finished:one", Kind::Finished, "Работа готова");
        done.session = crate::panel::owner_notices::views::session_token("host", "codex", "thread");
        done.title = "thread".to_owned();
        let detailed = notice_payload(&done, true);
        assert_eq!(detailed["notification"]["title"], "codex/thread");
        assert_eq!(detailed["notification"]["navigate"], "/#/session/codex%3Athread?hostId=host");
        assert!(notice_payload(&done, false)["sessionLink"].is_null());
    }

    #[test]
    fn a_kind_turned_off_only_stands_on_the_page() {
        let data = Data { notices: vec![notice("q", Kind::Question, "x"), notice("finished:a:1", Kind::Finished, "y")], ..Data::default() };
        let off = allowed(&data, &Settings { finished: false, ..Settings::default() });
        assert_eq!(off.notices[0].ring_at, Some(0));
        assert_eq!(off.notices[1].ring_at, None);
    }
}
