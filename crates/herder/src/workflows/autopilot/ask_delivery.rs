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
    /// The run ended and every delivery it made was refused with `effect: none`: nothing reached the chat.
    NotSent,
    /// Anything else: a send may have landed, so it is never repeated by this path.
    Unknown,
}

/// Pure: the outcome of one attempt from its phase and every delivery it made. Not sent only when
/// the attempt ended, made at least one delivery, and each one was refused with `effect: none`
/// and none landed. A still open run, or one with no delivery recorded, is unknown.
pub fn delivery_of(phase: Phase, dispatches: &[Value]) -> Delivery {
    match phase {
        Phase::Completed => Delivery::Sent,
        Phase::Open => Delivery::Unknown,
        Phase::Ended if !dispatches.is_empty() && dispatches.iter().all(not_sent) => Delivery::NotSent,
        Phase::Ended => Delivery::Unknown,
    }
}

/// Pure: the dispatch entries of a job result, one per delivery the run made. Empty when none.
pub fn dispatches_of(result: &Value) -> Vec<Value> {
    result["dispatch"]
        .as_object()
        .map(|dispatch| dispatch.values().cloned().collect())
        .unwrap_or_default()
}

/// Pure: the first refusal recorded by any delivery of a run, or `Null` when none was refused.
pub fn refusal_of(dispatches: &[Value]) -> Value {
    dispatches
        .iter()
        .map(|entry| &entry["refusal"])
        .find(|refusal| !refusal.is_null())
        .cloned()
        .unwrap_or(Value::Null)
}

/// Pure: a dispatch entry that may have reached the chat: dispatched, awaiting a receipt, or with a turn id.
fn landed(entry: &Value) -> bool {
    entry["dispatched"] == true || entry["awaiting_receipt"] == true || !entry["turn_id"].is_null()
}

/// Pure: a dispatch entry known not to have reached the chat.
fn not_sent(entry: &Value) -> bool {
    entry["refusal"]["effect"] == "none" && !landed(entry)
}

/// Pure: the refused code and, when the chat gave one, its actionable reason (`code: reason`).
fn cause(refusal: &Value) -> String {
    let code = refusal["code"].as_str().unwrap_or("no code");
    match refusal["reason"].as_str() {
        Some(reason) => format!("{code}: {reason}"),
        None => code.to_owned(),
    }
}

/// Pure: one warning per pending ask whose latest attempt ended without being sent or answered.
/// A not-sent attempt says when it is retried; an unknown one says it is not resent.
pub fn warnings(chat: &str, pending: &[Intent], runs: &[RunView], now_ms: u64) -> Vec<String> {
    pending
        .iter()
        .filter(|intent| intent.receipt.is_none() && is_ask(&intent.effect))
        .filter_map(|intent| {
            let latest = ask_run::latest_attempt(runs, &intent.key)?;
            if latest.phase != Phase::Ended {
                return None;
            }
            let cause = cause(&refusal_of(&latest.dispatches));
            Some(match delivery_of(latest.phase, &latest.dispatches) {
                Delivery::NotSent => match ask_run::next_attempt(runs, &intent.key) {
                    Some(next) => format!(
                        "chat {chat}: ask {} not sent ({cause}); attempt {next} {}",
                        intent.key,
                        when(ask_run::retry_wait_min(runs, &intent.key, now_ms))
                    ),
                    None => format!(
                        "chat {chat}: ask {} not sent ({cause}) after {} attempts; not retried",
                        intent.key,
                        ask_run::attempt_of(latest)
                    ),
                },
                Delivery::Unknown | Delivery::Sent => {
                    let recorded = latest.dispatches.iter().any(|entry| entry["last_error"].as_str() == Some(super::unknown_ask::RECORDED_UNKNOWN));
                    if recorded {
                        let (looks, _, _) = super::unknown_ask::look_state(&latest.result);
                        format!(
                            "chat {chat}: {} could not be asked ({});{} the executor keeps its DONE text",
                            role_name(&intent.effect),
                            super::unknown_ask::RECORDED_UNKNOWN,
                            if looks == 0 { " checking the role chat" } else { " role-chat recovery is pending" }
                        )
                    } else {
                        format!(
                            "chat {chat}: ask {} ended with an unknown delivery outcome; not resent, reconcile by key",
                            intent.key
                        )
                    }
                },
            })
        })
        .collect()
}

/// Pure: when the next attempt goes, in the words of a warning.
fn when(wait_min: u64) -> String {
    if wait_min <= 1 { "on the next minute".into() } else { format!("in {wait_min} min") }
}

fn role_name(effect: &Effect) -> &'static str {
    match effect {
        Effect::AskSummarizer { .. } => "summarizer",
        Effect::AskLeader { .. } => "leader",
        _ => "role",
    }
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

    /// The production shape of a refused delivery: `delivery_refused` with the reason in `reason`.
    fn refused_by(reason: &str) -> Value {
        json!({"code": "delivery_refused", "effect": "none", "reason": reason})
    }

    fn refused() -> Value {
        json!({"dispatched": false, "refusal": refused_by("mode_requires_idle")})
    }

    fn landed() -> Value {
        json!({"dispatched": true, "refusal": null, "awaiting_receipt": false, "turn_id": "t1"})
    }

    fn unknown() -> Value {
        json!({"dispatched": false, "refusal": {"code": "outcome_unknown", "effect": "unknown"}})
    }

    #[test]
    fn autopilot_ask_delivery_outcome_table() {
        let cases: Vec<(&str, Phase, Vec<Value>, Delivery)> = vec![
            ("completed without delivery", Phase::Completed, vec![], Delivery::Sent),
            ("completed after refusal", Phase::Completed, vec![refused()], Delivery::Sent),
            ("open without delivery", Phase::Open, vec![], Delivery::Unknown),
            ("open after refusal", Phase::Open, vec![refused()], Delivery::Unknown),
            ("ended, no delivery recorded", Phase::Ended, vec![], Delivery::Unknown),
            ("ended, refused none", Phase::Ended, vec![refused()], Delivery::NotSent),
            (
                "ended, refused none, activity unknown",
                Phase::Ended,
                vec![json!({"refusal": {"code": "activity_unknown", "effect": "none"}})],
                Delivery::NotSent,
            ),
            ("ended, refused unknown", Phase::Ended, vec![unknown()], Delivery::Unknown),
            ("ended, refused effect missing", Phase::Ended, vec![json!({"refusal": {"code": "x"}})], Delivery::Unknown),
            ("ended, no refusal", Phase::Ended, vec![json!({"dispatched": false})], Delivery::Unknown),
        ];
        for (name, phase, dispatches, expected) in cases {
            assert_eq!(delivery_of(phase, &dispatches), expected, "{name}");
        }
    }

    #[test]
    fn autopilot_ask_delivery_run_sequence_table() {
        let awaiting = json!({"dispatched": false, "refusal": null, "awaiting_receipt": true});
        let cases: Vec<(&str, Vec<Value>, Delivery)> = vec![
            ("refused then landed", vec![refused(), landed()], Delivery::Unknown),
            ("landed then refused", vec![landed(), refused()], Delivery::Unknown),
            ("refused then unknown", vec![refused(), unknown()], Delivery::Unknown),
            ("refused then awaiting receipt", vec![refused(), awaiting], Delivery::Unknown),
            ("refused then refused", vec![refused(), refused()], Delivery::NotSent),
            ("refused then refused with another reason", vec![refused(), json!({"dispatched": false, "refusal": refused_by("denied")})], Delivery::NotSent),
            ("refused then no refusal", vec![refused(), json!({"dispatched": false})], Delivery::Unknown),
        ];
        for (name, dispatches, expected) in cases {
            assert_eq!(delivery_of(Phase::Ended, &dispatches), expected, "{name}");
        }
        assert_eq!(delivery_of(Phase::Open, &[refused(), refused()]), Delivery::Unknown, "open run with two refusals");
    }

    #[test]
    fn autopilot_ask_delivery_dispatches_table() {
        let cases: Vec<(&str, Value, usize)> = vec![
            ("no result", Value::Null, 0),
            ("no dispatch", json!({"answer": 1}), 0),
            ("one dispatch", json!({"dispatch": {"0:agent.ask": refused()}}), 1),
            ("two dispatches", json!({"dispatch": {"0:agent.ask": refused(), "1:agent.ask": landed()}}), 2),
        ];
        for (name, result, expected) in cases {
            assert_eq!(dispatches_of(&result).len(), expected, "{name}");
        }
    }

    #[test]
    fn autopilot_ask_delivery_refusal_of_table() {
        let first = refused_by("mode_requires_idle");
        let cases: Vec<(&str, Vec<Value>, Value)> = vec![
            ("no dispatch", vec![], Value::Null),
            ("dispatch without refusal", vec![landed()], Value::Null),
            ("first refusal", vec![refused()], first.clone()),
            ("refusal after landed", vec![landed(), refused()], first),
        ];
        for (name, dispatches, expected) in cases {
            assert_eq!(refusal_of(&dispatches), expected, "{name}");
        }
    }

    fn ask_intent(key: &str, receipt: Option<&str>) -> Intent {
        Intent {
            key: key.into(),
            effect: Effect::AskLeader { session: "s".into(), result_id: "r".into(), prompt: "p".into() },
            receipt: receipt.map(str::to_owned),
            attempts: 0,
            handed: None,
        }
    }

    fn run(key: &str, number: u32, phase: Phase, dispatches: Vec<Value>) -> RunView {
        let ask = Ask { key: key.into(), session: "s".into(), role: Role::Leader, prompt: "p".into() };
        RunView {
            kind: "workflow".into(),
            request_key: run_request_key(ASK_WORKFLOW, &ask_run::run_key(key, number)),
            phase,
            args: ask_run::ask_args(&ask, number),
            result: Value::Null,
            dispatches,
            updated_ms: 0,
        }
    }

    #[test]
    fn autopilot_ask_delivery_warning_table() {
        let cases: [(&str, Vec<Intent>, Vec<RunView>, Vec<&str>); 9] = [
            ("open run has no warning", vec![ask_intent("k", None)], vec![run("k", 1, Phase::Open, vec![])], vec![]),
            ("answered ask has no warning", vec![ask_intent("k", None)], vec![run("k", 1, Phase::Completed, vec![])], vec![]),
            ("receipt already taken", vec![ask_intent("k", Some("r"))], vec![run("k", 1, Phase::Ended, vec![refused()])], vec![]),
            (
                "not sent, retry next minute, reason shown",
                vec![ask_intent("k", None)],
                vec![run("k", 1, Phase::Ended, vec![refused()])],
                vec!["chat c: ask k not sent (delivery_refused: mode_requires_idle); attempt 2 on the next minute"],
            ),
            (
                "not sent without reason names the code",
                vec![ask_intent("k", None)],
                vec![run("k", 1, Phase::Ended, vec![json!({"dispatched": false, "refusal": {"code": "delivery_refused", "effect": "none"}})])],
                vec!["chat c: ask k not sent (delivery_refused); attempt 2 on the next minute"],
            ),
            (
                "not sent, attempts used up",
                vec![ask_intent("k", None)],
                (1..=9).map(|number| run("k", number, Phase::Ended, vec![refused()])).collect(),
                vec!["chat c: ask k not sent (delivery_refused: mode_requires_idle) after 9 attempts; not retried"],
            ),
            (
                "not sent, a later attempt says its pause",
                vec![ask_intent("k", None)],
                (1..=4).map(|number| run("k", number, Phase::Ended, vec![refused()])).collect(),
                vec!["chat c: ask k not sent (delivery_refused: mode_requires_idle); attempt 5 in 7 min"],
            ),
            (
                "refused then landed in the same run is an unknown outcome",
                vec![ask_intent("k", None)],
                vec![run("k", 1, Phase::Ended, vec![refused(), landed()])],
                vec!["chat c: ask k ended with an unknown delivery outcome; not resent, reconcile by key"],
            ),
            (
                "unknown outcome is named, not retried",
                vec![ask_intent("k", None)],
                vec![run("k", 1, Phase::Ended, vec![unknown()])],
                vec!["chat c: ask k ended with an unknown delivery outcome; not resent, reconcile by key"],
            ),
        ];
        for (name, pending, runs, expected) in cases {
            assert_eq!(warnings("c", &pending, &runs, 0), expected, "{name}");
        }
    }
}
