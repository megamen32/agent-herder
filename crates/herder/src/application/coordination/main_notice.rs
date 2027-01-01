//! Durable main-session notice for an existing letter or an exact running turn.
//! The caller must bind the ordinary delivery to the verified owner server
//! first. This module does not resolve a session, create a letter or send it.
use super::{
    channel::{
        Entry, Outcome,
        address::{COORDINATOR, Standing, standing},
        main_notice::Event,
        render_entry,
        session::canonical,
    },
    channel_store::ChannelStore,
    mailbox_wake::TopicWake,
};
use serde_json::Value;
use std::io;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claim {
    id: String,
    key: String,
}

/// Reserve the current holder's intent against the existing delivery's
/// idempotency key before adding text. Different keys cannot race to attach it;
/// replay of the same key has the same text after a restart.
pub fn attach(
    store: &ChannelStore,
    due: &TopicWake,
    args: &mut Value,
) -> io::Result<Option<Claim>> {
    if due.wake.letters.is_empty() || args["mode"] != "current" {
        return Ok(None);
    }
    let Some(session) = args["session_ref"].as_str() else {
        return Ok(None);
    };
    if canonical(session) != canonical(&due.wake.session) {
        return Ok(None);
    }
    let Some(key) = args["request_key"]
        .as_str()
        .filter(|key| key.starts_with("mailbox-"))
    else {
        return Ok(None);
    };
    let Some(message) = args["message"].as_str() else {
        return Ok(None);
    };
    let claim = reserve(store, &due.topic, session, Some((&due.wake.member, key)))?;
    if claim.is_some() {
        // Keep the existing opening marker (used to distinguish delivered
        // letters from the owner's actual words).
        args["message"] = Value::String(format!("{message}\\n\\n{}", body(&due.topic)));
    }
    Ok(claim)
}

/// No fallback to a wake: an exact expected turn pins the native handoff.
/// No active turn identity means the intent stays for the first letter.
pub fn into_turn(
    store: &ChannelStore,
    topic: &str,
    session: &str,
    turn: &str,
) -> io::Result<Option<(Claim, Value)>> {
    if turn.is_empty() || turn.len() > 4096 || turn.chars().any(char::is_control) {
        return Ok(None);
    }
    Ok(reserve(store, topic, session, None)?.map(|claim| {
        let args = serde_json::json!({
            "session_ref":session,
            "mode":"current",
            "expected_turn":turn,
            "request_key":claim.key,
            "message":format!("{}{topic}:\\n\\n{}", super::mailbox_notice::OPENING, body(topic)),
        });
        (claim, args)
    }))
}

fn body(topic: &str) -> String {
    format!(
        "You are the main session of project {topic}: letters to coordinator@{topic} come here; lead the project plan. To release the role, use mailbox_join with role coordinator and release:true. \\nГлавная сессия проекта {topic}: письма координатору приходят сюда, ведите план проекта. Отказ от роли: mailbox_join, role coordinator, release:true."
    )
}

fn reserve(
    store: &ChannelStore,
    topic: &str,
    session: &str,
    ordinary: Option<(&str, &str)>,
) -> io::Result<Option<Claim>> {
    let Some(path) = store.topic_path(topic) else {
        return Ok(None);
    };
    let now = super::now_ms();
    store.transact(&path, |channel| {
        let no = || Outcome {
            line: None,
            result: None,
        };
        let Some(role) = channel.addresses.get(COORDINATOR) else {
            return no();
        };
        let Some(notice) = channel.main_notice.as_ref() else {
            return no();
        };
        let bound = channel
            .members
            .get(&notice.member)
            .and_then(|member| member.session.as_deref());
        if notice.consumed
            || role.holder.as_deref() != Some(notice.member.as_str())
            || standing(role, now) != Standing::Live
            || role.via.as_deref() != Some("herder")
            || canonical(&notice.session) != canonical(session)
            || !bound.is_some_and(|bound| canonical(bound) == canonical(session))
        {
            return no();
        }
        let key = if let Some((member, key)) = ordinary {
            if notice.member != member
                || notice
                    .key
                    .as_deref()
                    .is_some_and(|reserved| reserved != key)
            {
                return no();
            }
            key.to_owned()
        } else {
            // Only a fresh assignment attempts a standalone steer, never a
            // retry with a different turn or with a different payload.
            if notice.key.is_some() {
                return no();
            }
            format!("mailbox-main-notice-{}", notice.id)
        };
        let claim = Claim {
            id: notice.id.clone(),
            key: key.clone(),
        };
        let line = notice.key.is_none().then(|| {
            render_entry(&Entry::MainNotice(Event::Claim {
                id: claim.id.clone(),
                key,
            }))
        });
        Outcome {
            line,
            result: Some(claim),
        }
    })
}

/// Confirmed or unknown delivery consumes the intent. Only a definite
/// no-send releases it for a later ordinary letter. Never retry an unknown
/// provider effect using another delivery key.
pub fn settle(store: &ChannelStore, topic: &str, claim: &Claim, consumed: bool) -> io::Result<()> {
    let Some(path) = store.topic_path(topic) else {
        return Ok(());
    };
    store.transact(&path, |channel| {
        let matched = channel.main_notice.as_ref().is_some_and(|notice| {
            !notice.consumed
                && notice.id == claim.id
                && notice.key.as_deref() == Some(claim.key.as_str())
        });
        let line = matched.then(|| {
            render_entry(&Entry::MainNotice(if consumed {
                Event::Consume {
                    id: claim.id.clone(),
                    key: claim.key.clone(),
                }
            } else {
                Event::Release {
                    id: claim.id.clone(),
                    key: claim.key.clone(),
                }
            }))
        });
        Outcome { line, result: () }
    })
}

#[cfg(test)]
#[path = "main_notice_tests.rs"]
mod tests;
