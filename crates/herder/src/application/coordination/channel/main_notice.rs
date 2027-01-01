//! Durable state of a notice that rides on an existing mailbox delivery.
//! These are log records, never posts, so they cannot make a wake due.
use super::{address::COORDINATOR, model::Channel, session::canonical};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Event {
    Create {
        id: String,
        member: String,
        session: String,
    },
    Claim {
        id: String,
        key: String,
    },
    Release {
        id: String,
        key: String,
    },
    Consume {
        id: String,
        key: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub id: String,
    pub member: String,
    pub session: String,
    pub key: Option<String>,
    pub consumed: bool,
}

impl Event {
    pub fn valid(&self) -> bool {
        let bounded = |text: &str| {
            !text.is_empty() && text.len() <= 256 && !text.chars().any(char::is_control)
        };
        match self {
            Event::Create {
                id,
                member,
                session,
            } => bounded(id) && bounded(member) && bounded(session),
            Event::Claim { id, key } | Event::Release { id, key } | Event::Consume { id, key } => {
                bounded(id) && bounded(key)
            }
        }
    }
}

pub(super) fn fold(channel: &mut Channel, event: Event) {
    match event {
        Event::Create {
            id,
            member,
            session,
        } => {
            let Some(role) = channel.addresses.get(COORDINATOR) else {
                return;
            };
            let bound = channel
                .members
                .get(&member)
                .and_then(|row| row.session.as_deref());
            if role.via.as_deref() == Some("herder")
                && role.holder.as_deref() == Some(member.as_str())
                && bound.is_some_and(|bound| canonical(bound) == canonical(&session))
                && channel
                    .main_notice
                    .as_ref()
                    .is_none_or(|notice| notice.id != id)
            {
                channel.main_notice = Some(Notice {
                    id,
                    member,
                    session,
                    key: None,
                    consumed: false,
                });
            }
        }
        Event::Claim { id, key } => {
            if let Some(notice) = channel
                .main_notice
                .as_mut()
                .filter(|n| n.id == id && !n.consumed && n.key.is_none())
            {
                notice.key = Some(key);
            }
        }
        Event::Release { id, key } => {
            if let Some(notice) = channel
                .main_notice
                .as_mut()
                .filter(|n| n.id == id && !n.consumed && n.key.as_deref() == Some(key.as_str()))
            {
                notice.key = None;
            }
        }
        Event::Consume { id, key } => {
            if let Some(notice) = channel
                .main_notice
                .as_mut()
                .filter(|n| n.id == id && n.key.as_deref() == Some(key.as_str()))
            {
                notice.consumed = true;
            }
        }
    }
}
