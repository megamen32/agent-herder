//! Durable queue decisions. Session must already be the canonical session identity.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role { Summarizer, Leader }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ask { pub key: String, pub session: String, pub role: Role, pub prompt: String }

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queue { pub entries: Vec<Ask> }

pub fn enqueue(queue: &Queue, ask: Ask) -> Result<Queue, &'static str> {
    if ask.key.is_empty() || ask.session.is_empty() { return Err("missing ask identity"); }
    if let Some(existing) = queue.entries.iter().find(|item| item.key == ask.key) {
        return if existing == &ask { Ok(queue.clone()) } else { Err("ask key conflict") };
    }
    let mut next = queue.clone();
    next.entries.push(ask);
    Ok(next)
}

pub fn next<'a>(queue: &'a Queue, session: &str) -> Option<&'a Ask> {
    queue.entries.iter().find(|item| item.session == session)
}

// Only complete after the prior delivery is reconciled and the chat is free.
pub fn complete(queue: &Queue, session: &str, key: &str) -> Result<Queue, &'static str> {
    if next(queue, session).is_none_or(|item| item.key != key) { return Err("not session owner"); }
    let mut updated = queue.clone();
    updated.entries.retain(|item| item.key != key);
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(key: &str, session: &str, role: Role) -> Ask {
        Ask { key: key.into(), session: session.into(), role, prompt: format!("prompt-{key}") }
    }
    #[test]
    fn autopilot_queue_boundaries() {
        let empty = Queue::default();
        for (key, session, valid) in [("", "s", false), ("k", "", false), ("k", "s", true)] {
            assert_eq!(enqueue(&empty, ask(key, session, Role::Leader)).is_ok(), valid);
        }
        assert_eq!(next(&empty, "s"), None);
        assert!(complete(&empty, "s", "k").is_err());
        let queue = enqueue(&empty, ask("k", "s", Role::Leader)).unwrap();
        assert_eq!(complete(&queue, "s", "k").unwrap(), empty);
    }

    #[test]
    fn autopilot_ask_queue_serializes_shared_canonical_sessions() {
        let a = ask("run-a", "shared", Role::Summarizer);
        let b = ask("run-b", "shared", Role::Leader);
        let c = ask("run-c", "other", Role::Leader);
        let mut queue = Queue::default();
        for item in [&a, &b, &c] { queue = enqueue(&queue, item.clone()).unwrap(); }
        assert_eq!(enqueue(&queue, a.clone()).unwrap(), queue);
        assert!(enqueue(&queue, ask("run-a", "other", Role::Leader)).is_err());
        assert_eq!(next(&queue, "shared"), Some(&a));
        assert_eq!(next(&queue, "other"), Some(&c));
        assert!(complete(&queue, "shared", "run-b").is_err());
        assert_eq!(next(&queue, "shared"), Some(&a));
        queue = complete(&queue, "shared", "run-a").unwrap();
        assert_eq!(next(&queue, "shared"), Some(&b));
        let roundtrip: Queue = serde_json::from_str(&serde_json::to_string(&queue).unwrap()).unwrap();
        assert_eq!(roundtrip, queue);
        assert!(complete(&queue, "missing", "run-b").is_err());
    }
}
