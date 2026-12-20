//! Pure decisions on what a refused ask delivery means: sent, not sent (retry on the next
//! redrive, bounded) or unknown (never resent with the same request key). The shell that
//! records the refusal on the admitted run is `app_dispatch.rs`; the redrive is `tick_loop.rs`.
use super::{
    ask_run::{self, Phase, RunView},
    tick::{Effect, Intent},
};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// The admitted run completed: the answer exists.
    Sent,
    /// The run ended and the chat reported `effect: none`: nothing reached the chat.
    NotSent,
    /// Anything else: the send may have landed, so it is never repeated by this path.
    Unknown,
}

/// Pure: the outcome of one attempt from its phase and the refusal its dispatch recorded.
pub fn delivery_of(phase: Phase, refusal: &Value) -> Delivery {
    match phase {
        Phase::Completed => Delivery::Sent,
        Phase::Open => Delivery::Unknown,
        Phase::Ended if refusal["effect"] == "none" => Delivery::NotSent,
        Phase::Ended => Delivery::Unknown,
    }
}

/// Pure: the refusal recorded by any dispatch of a job result, or `Null` when none was.
pub fn refusal_in(result: &Value) -> Value {
    result["dispatch"]
        .as_object()
        .and_then(|dispatch| {
            dispatch
                .values()
                .map(|entry| &entry["refusal"])
                .find(|refusal| !refusal.is_null())
                .cloned()
        })
        .unwrap_or(Value::Null)
}

/// Pure: one warning per pending ask whose latest attempt ended without being sent or answered.
/// A not-sent attempt says whether the next minute retries it; an unknown one says it is not resent.
pub fn warnings(chat: &str, pending: &[Intent], runs: &[RunView]) -> Vec<String> {
    pending
        .iter()
        .filter(|intent| intent.receipt.is_none() && is_ask(&intent.effect))
        .filter_map(|intent| {
            let latest = ask_run::latest_attempt(runs, &intent.key)?;
            if latest.phase != Phase::Ended {
                return None;
            }
            let code = latest.refusal["code"].as_str().unwrap_or("no code");
            Some(match delivery_of(latest.phase, &latest.refusal) {
                Delivery::NotSent => match ask_run::next_attempt(runs, &intent.key) {
                    Some(next) => format!(
                        "chat {chat}: ask {} not sent ({code}); attempt {next} on the next minute",
                        intent.key
                    ),
                    None => format!(
                        "chat {chat}: ask {} not sent ({code}) after {} attempts; not retried",
                        intent.key,
                        ask_run::attempt_of(latest)
                    ),
                },
                Delivery::Unknown | Delivery::Sent => format!(
                    "chat {chat}: ask {} ended with an unknown delivery outcome; not resent, reconcile by key",
                    intent.key
                ),
            })
        })
        .collect()
}

fn is_ask(effect: &Effect) -> bool {
    matches!(effect, Effect::AskSummarizer { .. } | Effect::AskLeader { .. })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::autopilot::ask_queue::{Ask, Role};
    use crate::workflows::autopilot::{ask_run::ASK_WORKFLOW, production_edges::run_request_key};
    use serde_json::json;

    #[test]
    fn autopilot_ask_delivery_outcome_table() {
        let not_sent = json!({"code": "refused:mode_requires_idle", "effect": "none"});
        let unknown = json!({"code": "outcome_unknown", "effect": "unknown"});
        let cases = [
            ("completed", Phase::Completed, Value::Null, Delivery::Sent),
            ("completed after refusal", Phase::Completed, not_sent.clone(), Delivery::Sent),
            ("open", Phase::Open, Value::Null, Delivery::Unknown),
            ("ended, effect none", Phase::Ended, not_sent.clone(), Delivery::NotSent),
            ("ended, effect none, activity unknown", Phase::Ended, json!({"code": "activity_unknown", "effect": "none"}), Delivery::NotSent),
            ("ended, effect unknown", Phase::Ended, unknown, Delivery::Unknown),
            ("ended, no refusal", Phase::Ended, Value::Null, Delivery::Unknown),
            ("ended, effect missing", Phase::Ended, json!({"code": "x"}), Delivery::Unknown),
        ];
        for (name, phase, refusal, expected) in cases {
            assert_eq!(delivery_of(phase, &refusal), expected, "{name}");
        }
    }

    #[test]
    fn autopilot_ask_delivery_refusal_in_table() {
        let refusal = json!({"code": "refused:mode_requires_idle", "effect": "none"});
        let cases = [
            ("no result", Value::Null, Value::Null),
            ("no dispatch", json!({"answer": 1}), Value::Null),
            ("dispatch without refusal", json!({"dispatch": {"k": {"dispatched": true}}}), Value::Null),
            ("dispatch with refusal", json!({"dispatch": {"k": {"refusal": refusal.clone()}}}), refusal.clone()),
        ];
        for (name, result, expected) in cases {
            assert_eq!(refusal_in(&result), expected, "{name}");
        }
    }

    fn ask_intent(key: &str, receipt: Option<&str>) -> Intent {
        Intent {
            key: key.into(),
            effect: Effect::AskLeader { session: "s".into(), result_id: "r".into(), prompt: "p".into() },
            receipt: receipt.map(str::to_owned),
        }
    }

    fn run(key: &str, number: u32, phase: Phase, refusal: Value) -> RunView {
        let ask = Ask { key: key.into(), session: "s".into(), role: Role::Leader, prompt: "p".into() };
        RunView {
            kind: "workflow".into(),
            request_key: run_request_key(ASK_WORKFLOW, &ask_run::run_key(key, number)),
            phase,
            args: ask_run::ask_args(&ask, number),
            result: Value::Null,
            refusal,
        }
    }

    #[test]
    fn autopilot_ask_delivery_warning_table() {
        let not_sent = json!({"code": "refused:mode_requires_idle", "effect": "none"});
        let unknown = json!({"code": "outcome_unknown", "effect": "unknown"});
        let cases: [(&str, Vec<Intent>, Vec<RunView>, Vec<&str>); 6] = [
            ("open run has no warning", vec![ask_intent("k", None)], vec![run("k", 1, Phase::Open, Value::Null)], vec![]),
            ("answered ask has no warning", vec![ask_intent("k", None)], vec![run("k", 1, Phase::Completed, Value::Null)], vec![]),
            ("receipt already taken", vec![ask_intent("k", Some("r"))], vec![run("k", 1, Phase::Ended, not_sent.clone())], vec![]),
            (
                "not sent, retry next minute",
                vec![ask_intent("k", None)],
                vec![run("k", 1, Phase::Ended, not_sent.clone())],
                vec!["chat c: ask k not sent (refused:mode_requires_idle); attempt 2 on the next minute"],
            ),
            (
                "not sent, attempts used up",
                vec![ask_intent("k", None)],
                vec![
                    run("k", 1, Phase::Ended, not_sent.clone()),
                    run("k", 2, Phase::Ended, not_sent.clone()),
                    run("k", 3, Phase::Ended, not_sent.clone()),
                ],
                vec!["chat c: ask k not sent (refused:mode_requires_idle) after 3 attempts; not retried"],
            ),
            (
                "unknown outcome is named, not retried",
                vec![ask_intent("k", None)],
                vec![run("k", 1, Phase::Ended, unknown)],
                vec!["chat c: ask k ended with an unknown delivery outcome; not resent, reconcile by key"],
            ),
        ];
        for (name, pending, runs, expected) in cases {
            assert_eq!(warnings("c", &pending, &runs), expected, "{name}");
        }
    }
}
