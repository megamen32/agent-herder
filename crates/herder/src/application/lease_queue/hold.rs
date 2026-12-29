//! A hold that ends by itself. Whoever holds a resource because of something
//! names it in `until`; herder looks whether that has ended and lifts the hold
//! then, so nobody has to be awake to lift it. The TTL ends it in any case, and
//! what cannot be read is not taken for ended.

use super::notice::{TOPIC, purpose};
use super::turn::{HERDER, address, member};
use crate::application::coordination::{
    channel::{Channel, GoalState},
    mailbox_cold::is_quiet,
};
use crate::application::session_children::activity_ms;
use serde_json::{Value, json};
use std::fmt;

/// How long a hold with a condition lasts at most, in seconds, unless its
/// holder says otherwise.
pub const TTL: u64 = 6 * 3600;
/// A session between two turns looks finished; it is, after so long a rest.
const REST_MS: i64 = 10 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Until {
    /// A session has stopped working.
    Session(String),
    /// A workflow run has ended, however it did.
    Run(String),
    /// An item of a shared list is closed.
    Item { topic: String, id: String },
}

impl Until {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Some(run) = text.strip_prefix("run:") {
            return (!run.is_empty()).then(|| Self::Run(run.into()));
        }
        if let Some(item) = text.strip_prefix("item:") {
            let (topic, id) = item.split_once('/')?;
            return (!topic.is_empty() && !id.is_empty()).then(|| Self::Item { topic: topic.into(), id: id.into() });
        }
        address(text).map(Self::Session)
    }

    /// The condition of whoever holds a resource now, by `Operation::Status`.
    pub fn of(status: &Value) -> Option<Self> {
        Self::parse(status["holder"]["until"].as_str()?)
    }
}

impl fmt::Display for Until {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session(session) => f.write_str(session),
            Self::Run(run) => write!(f, "run:{run}"),
            Self::Item { topic, id } => write!(f, "item:{topic}/{id}"),
        }
    }
}

/// What a caller hears whose condition nobody can check.
pub fn unusable(until: Option<&str>) -> Option<String> {
    let given = until.filter(|given| Until::parse(given).is_none())?;
    Some(format!(
        "until \"{given}\" was left out: name session:<ref>, run:<workflow run> or item:<topic>/<id>. Without it only ttl ends this hold."
    ))
}

/// By the answer of `session_status`.
pub fn session_ended(status: &Value, now_ms: i64) -> bool {
    let last = activity_ms(&status["lastActivityAt"]).and_then(|at| i64::try_from(at).ok());
    is_quiet(status) && last.is_some_and(|last| now_ms.saturating_sub(last) >= REST_MS)
}

/// By the answer of `workflow_status`. An interrupted run is not over: herder resumes it.
pub fn run_ended(status: &Value) -> bool {
    let ended = ["completed", "failed", "cancelled"];
    let run = &status["run"];
    [&run["status"], &run["state"]].iter().any(|state| state.as_str().is_some_and(|state| ended.contains(&state)))
}

pub fn item_closed(channel: &Channel, id: &str) -> bool {
    let item = channel.tasks.get(&id.trim().to_lowercase());
    item.is_some_and(|item| matches!(item.goal.state, GoalState::Done | GoalState::Cancelled))
}

/// `mailbox_post` arguments that say the hold is gone. Its holder is named, so
/// that it does not go on believing in it; nobody is woken for that alone.
pub fn lifted_letter(resource: &str, holder: &Value) -> Option<Value> {
    let (name, queue_id, until) = (holder["session_id"].as_str()?, holder["queue_id"].as_str()?, holder["until"].as_str()?);
    let reason = purpose(holder).map(|purpose| format!(" ({purpose})")).unwrap_or_default();
    Some(json!({
        "topic": TOPIC,
        "tag": "report",
        "me": HERDER,
        "to": [member(name)],
        "nonce": format!("lifted:{queue_id}"),
        "text": format!("{resource} свободен: {name} держал его{reason}, пока не закончится {until}. Это закончилось, herder снял удержание сам."),
    }))
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::*;
    use crate::application::coordination::channel::fold;

    #[test]
    fn a_condition_names_a_session_a_run_or_an_item() {
        for text in ["session:abc", "claude-web:session_1", "run:wf-1", "item:agent-herder/ship-it"] {
            assert_eq!(Until::parse(text).expect(text).to_string(), text);
            assert_eq!(unusable(Some(text)), None);
        }
        for text in ["", "run:", "item:x", "item:/x", "when it is done", "tomorrow"] {
            assert_eq!(Until::parse(text), None, "{text}");
            assert!(unusable(Some(text)).unwrap().contains("left out"));
        }
        assert_eq!(unusable(None), None);
    }

    #[test]
    fn only_a_clear_end_lifts() {
        let now = 1_798_206_298_705;
        let session = |state: &str, rest: i64| json!({"status": state, "lastActivityAt": now - rest});
        assert!(session_ended(&session("idle", REST_MS), now));
        for other in [session("idle", REST_MS - 1), session("running", REST_MS), json!({"status":"idle"}), Value::Null] {
            assert!(!session_ended(&other, now), "{other}");
        }
        for (state, ended) in [("completed", true), ("failed", true), ("running", false), ("waiting", false), ("interrupted", false)] {
            assert_eq!(run_ended(&json!({"run":{"state":state}})), ended, "{state}");
        }
        assert!(!run_ended(&json!({"code":"workflow_run_not_found"})));
        let list = |state: &str| fold(&format!("{}\n", json!({"type":"task","from":"a","id":"Ship","text":"t","state":state})));
        assert!(item_closed(&list("done"), "ship") && item_closed(&list("cancelled"), "Ship"));
        assert!(!item_closed(&list("active"), "ship") && !item_closed(&list("done"), "other"));
    }

    #[test]
    fn a_status_names_the_condition_and_the_letter_names_it_too() {
        let status = json!({"holder": {"session_id": "session:a", "queue_id": "q", "until": "run:2", "holder_info": {"purpose": "proof"}}});
        assert_eq!(Until::of(&status), Some(Until::Run("2".into())));
        assert_eq!(Until::of(&json!({"holder": null})), None);
        let told = lifted_letter("herder-restart", &status["holder"]).unwrap();
        assert_eq!((&told["topic"], &told["nonce"]), (&json!(TOPIC), &json!("lifted:q")));
        let text = told["text"].as_str().unwrap();
        assert!(["herder-restart", "proof", "run:2"].iter().all(|word| text.contains(word)), "{text}");
        assert_eq!(lifted_letter("r", &json!({"session_id": "a", "queue_id": "q"})), None, "no condition, nothing to lift");
    }

    #[test]
    fn a_look_at_an_older_condition_lifts_nothing() {
        let entry = json!({"queue_id": "q", "session_id": "a", "enqueued_at": 1, "ttl": 60, "until": "run:2"});
        let mut queue = super::super::types::Queue { holder: serde_json::from_value(entry).ok(), waiting: Default::default() };
        let mut lift = |until: &str| queue.run(Operation::Lift("a".into(), "q".into(), until.into()), 2)["status"].clone();
        assert_eq!(lift("run:1"), "absent");
        assert_eq!(lift("run:2"), "released");
    }

    #[test]
    #[cfg(unix)]
    fn the_condition_stays_with_the_lease_and_everyone_sees_it() {
        let dir = tempfile::tempdir().unwrap();
        let ask = |who: &str, ttl, until| {
            let op = acquire_op(who, ttl, None, until, std::time::Duration::from_secs(100));
            apply(dir.path(), "herder-restart", op, 100)
        };
        let held = ask("a", None, Some("session:1"));
        assert_eq!((&held["until"], &held["expires_at"]), (&json!("session:1"), &json!(100 + TTL)));
        assert!(letter("herder-restart", &held).unwrap()["text"].as_str().unwrap().contains("or sooner, when it ends session:1:"));
        let next = ask("b", Some(60), None);
        assert!(advice("herder-restart", &next).unwrap().contains("or as soon as this ends: session:1."));
        // Asked again, it may name another condition but does not lose the old one.
        assert_eq!(ask("a", None, None)["until"], "session:1");
        assert_eq!(ask("a", None, Some("run:2"))["until"], "run:2");
    }
}
