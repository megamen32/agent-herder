//! An unavailable owner at admission is distinct from a missing reply after a send.
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const PAUSE_MS: u64 = 180_000;
pub(super) const CODE: &str = "owner_adapter_unavailable";

pub(super) fn refusal(content: &Value) -> Option<&str> {
    (content["code"] == CODE && content["effect"] == "none")
        .then(|| content["reason"].as_str().unwrap_or(CODE))
}

pub(super) fn before_send(
    dispatch: &Value,
    target_session: &Value,
    busy: bool,
) -> bool {
    dispatch["dispatched"] != true
        && dispatch["attempts"] == 1
        && dispatch["create_check_at"].is_null()
        && !super::ask_accepted::reconcile::armed(dispatch)
        && (busy || dispatch["session_ref"].is_null() || *target_session == dispatch["session_ref"])
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Observation {
    pub(crate) instance: String,
    pub(crate) at: u64,
    pub(crate) reason: Option<String>,
    pub(crate) topic: String,
    pub(crate) item: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Episode {
    pub(crate) first: Observation,
    pub(crate) last: Observation,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Outages(pub(crate) std::collections::BTreeMap<String, Episode>);

impl Outages {
    /// One episode, across models and projects, until that instance creates a child again.
    pub(crate) fn observe(&mut self, event: Observation) -> bool {
        let key = event.instance.clone();
        let previous = self.0.get(&key);
        if previous.is_some_and(|episode| episode.last.at > event.at) {
            return false;
        }
        if event.reason.is_none() {
            return self.0.remove(&key).is_some();
        }
        let first = previous.map_or_else(|| event.clone(), |episode| episode.first.clone());
        self.0.insert(key, Episode { first, last: event });
        true
    }
}

pub(super) const WORKER_GONE: &str = "hand_out_worker_gone";

/// Do not release accepted work for a timeout or an ambiguous absence. The
/// owner must have confirmed the chat missing or the tracked turn ended.
pub(super) fn worker_is_gone(dispatch: &Value, missing: bool, terminal_without_reply: bool) -> bool {
    dispatch["dispatched"] == true
        && dispatch["hand_out_item"].is_array()
        && (missing || dispatch["owner_read_interrupted"] == true && terminal_without_reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_structured_no_effect_is_a_startup_refusal() {
        for (code, effect, expected) in [
            (CODE, "none", Some("init failed")),
            (CODE, "unknown", None),
            ("unauthorized", "none", None),
        ] {
            assert_eq!(refusal(&json!({"code":code,"effect":effect,"reason":"init failed"})), expected);
        }
    }

    #[test]
    fn a_previous_send_or_ambiguous_create_is_not_proven_unsent() {
        for (dispatch, expected) in [
            (json!({"attempts":1}), true),
            (json!({"attempts":2}), false),
            (json!({"attempts":1,"dispatched":true}), false),
            (json!({"attempts":1,"create_check_at":42}), false),
            (json!({"attempts":1,"session_ref":"session:worker"}), false),
        ] {
            assert_eq!(before_send(&dispatch, &Value::Null, false), expected);
        }
    }
    #[test]
    fn only_a_confirmed_absence_releases_the_hand_out_worker() {
        let working = json!({"dispatched":true,"hand_out_item":["plan","item"],"owner_read_interrupted":true});
        assert!(!worker_is_gone(&working, false, false));
        assert!(worker_is_gone(&working, true, false));
        assert!(worker_is_gone(&working, false, true));
        assert!(!worker_is_gone(&json!({"dispatched":true}), true, true));
        assert!(!worker_is_gone(&json!({"hand_out_item":["plan","item"]}), true, true));
    }
}
