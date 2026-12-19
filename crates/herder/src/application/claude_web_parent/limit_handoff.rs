//! Only an authorised workflow run supplies the event. Routing stays owner-side.
use crate::mcp::catalog::DeliveryPeer;
use serde_json::{Value, json};

pub(crate) fn ingress(
    name: &str,
    args: Value,
    key: Option<String>,
) -> Result<(Value, Option<String>), &'static str> {
    if name != "limit-handoff" {
        return Ok((args, key));
    }
    let model = std::env::var("AGENT_HERDER_LIMIT_HANDOFF_MODEL").ok();
    let (input, key) = prepare(args, model.as_deref())?;
    Ok((input, Some(key)))
}

pub(crate) fn same_input(name: &str, saved: &Value, incoming: &Value) -> bool {
    if name != "limit-handoff"
        || !saved["create"]["model"].is_string()
        || !incoming["create"]["model"].is_string()
    {
        return saved == incoming;
    }
    let mut replay = incoming.clone();
    replay["create"]["model"] = saved["create"]["model"].clone();
    // Older runs stored only the derived create request and reset.
    if saved.get("event").is_none() {
        replay.as_object_mut().unwrap().remove("event");
    }
    saved == &replay
}

fn prepare(args: Value, model: Option<&str>) -> Result<(Value, String), &'static str> {
    let args = crate::workflows::normalize_workflow_args(args);
    let invalid = "invalid_limit_handoff_event";
    if !matches!(args["event"].as_str(), Some("rate_limited" | "exhausted")) {
        return Err(invalid);
    }
    let parent: DeliveryPeer =
        serde_json::from_value(args["parent"].clone()).map_err(|_| invalid)?;
    if !super::is_claude_web(&parent) {
        return Err(invalid);
    }
    let id = args["event_id"]
        .as_str()
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 160
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
        .ok_or(invalid)?;
    let reset = args["reset_at_ms"]
        .as_u64()
        .filter(|t| (1..=8_640_000_000_000_000).contains(t))
        .unwrap_or_default();
    let brief = args["brief"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(invalid)?;
    let create = json!({
        "sender":parent, "on_complete":"notify_parent", "prompt":brief,
        "model":model.filter(|s| !s.trim().is_empty()).unwrap_or("opencodex/gpt-6.1-terra"),
        "request_key": format!("limit-handoff:{reset}:{id}"),
    });
    let parent_ref = format!("{}:{}", parent.host_id, parent.native_session_id);
    Ok((
        json!({"event":args["event"],"parent_ref":parent_ref,"create":create,"reset_at_ms":reset}),
        format!("limit-handoff:{id}"),
    ))
}

pub(crate) fn reset(key: &str) -> Option<u64> {
    let (time, id) = key.strip_prefix("limit-handoff:")?.split_once(':')?;
    time.parse().ok().filter(|_| !id.is_empty())
}

pub fn ready(not_before_ms: Option<u64>, now_ms: u64) -> bool {
    not_before_ms.is_none_or(|reset| now_ms >= reset)
}

/// Pure deadline and polling policy. Zero delay means escalation.
pub(crate) fn deadline(reset: u64, now: u64) -> u64 {
    (if reset == 0 { now } else { reset }) + 900_000
}

pub(crate) fn retry_delay(deadline: u64, now: u64) -> u64 {
    deadline.saturating_sub(now).min(30_000)
}

pub(crate) fn retry_create(effect: &str) -> bool {
    effect == "pending"
}

pub(crate) fn retry_relay_error(error: &str) -> bool {
    error.contains("gptadmin_unavailable")
}

#[cfg(test)]
mod decision_tests {
    use super::*;

    #[test]
    fn timing_table() {
        for (reset, now, expected_deadline, expected_delay) in [
            (0, 100, 900100, 30000),
            (42, 40, 900042, 30000),
            (42, 900041, 900042, 1),
            (42, 900042, 900042, 0),
            (42, 900043, 900042, 0),
            (42, 870042, 900042, 30000),
            (42, 870043, 900042, 29999),
            (42, 870041, 900042, 30000),
        ] {
            assert_eq!(deadline(reset, now), expected_deadline);
            assert_eq!(retry_delay(expected_deadline, now), expected_delay);
        }
    }

    #[test]
    fn create_retry_table() {
        for (effect, expected) in [("pending", true), ("confirmed", false), ("unknown", false), ("", false)] {
            assert_eq!(retry_create(effect), expected);
        }
        for (error, expected) in [("gptadmin_unavailable", true), ("Error: gptadmin_unavailable", true), ("other", false), ("", false)] {
            assert_eq!(retry_relay_error(error), expected);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn limit_handoff_input_replay() {
        let event = json!({"event":"exhausted","event_id":"a","brief":"finish","reset_at_ms":42,
            "parent":{"hostId":"claude-web","harness":"claude","nativeSessionId":"session_abc"}});
        let saved = prepare(event.clone(), Some("first")).unwrap().0;
        let retry = prepare(event.clone(), Some("next")).unwrap().0;
        assert!(same_input("limit-handoff", &saved, &retry));
        assert!(!same_input("other", &saved, &retry));
        for (field, value) in [
            ("event", json!("rate_limited")),
            ("brief", json!("changed")),
            ("reset_at_ms", json!(43)),
            ("event_id", json!("b")),
        ] {
            let mut changed = event.clone();
            changed[field] = value;
            assert!(!same_input(
                "limit-handoff",
                &saved,
                &prepare(changed, None).unwrap().0
            ));
        }
        let mut legacy = saved;
        legacy.as_object_mut().unwrap().remove("event");
        assert!(same_input("limit-handoff", &legacy, &retry));
    }

    #[test]
    fn limit_handoff_input_string() {
        let event = json!({"event":"exhausted","event_id":"a","brief":"finish",
            "parent":{"hostId":"claude-web","harness":"claude","nativeSessionId":"session_abc"}});
        let raw = Value::String(event.to_string());
        assert_eq!(prepare(raw, None), prepare(event, None));
        assert!(prepare(json!("bad"), None).is_err());
    }

    #[test]
    fn limit_handoff_event_preserves_brief_and_fences_replays() {
        let mut args = json!({"event":"rate_limited", "event_id":"abc", "reset_at_ms":1234,
            "brief":"  exact\nbrief ","parent":{"hostId":"claude-web","harness":"claude","nativeSessionId":"session_abc"}});
        let (input, key) = prepare(args.clone(), None).unwrap();
        assert_eq!(input["parent_ref"], "claude-web:session_abc");
        let input = &input["create"];
        assert_eq!(input["prompt"], args["brief"]);
        assert_eq!(input["model"], "opencodex/gpt-6.1-terra");
        assert_eq!(key, "limit-handoff:abc");
        assert_eq!(reset(input["request_key"].as_str().unwrap()), Some(1234));
        args["event"] = json!("exhausted");
        assert_eq!(
            prepare(args.clone(), Some("alternate")).unwrap().0["create"]["model"],
            "alternate"
        );
        args["parent"]["hostId"] = json!("untrusted");
        assert!(prepare(args.clone(), None).is_err());
        args["parent"]["hostId"] = json!("claude-web");
        args["event"] = json!("completed");
        assert!(prepare(args, None).is_err());
        assert_eq!(reset("normal"), None);
        assert_eq!(reset("limit-handoff:bad:abc"), None);
    }

    #[test]
    fn limit_handoff_unknown_reset_keeps_the_enrollment() {
        let args = json!({"event":"exhausted", "event_id":"missing-reset", "brief":"finish",
            "parent":{"hostId":"claude-web","harness":"claude","nativeSessionId":"session_abc"}});
        let (input, _) = prepare(args, None).unwrap();
        assert_eq!(input["reset_at_ms"], 0);
        assert_eq!(input["create"]["on_complete"], "notify_parent");
    }

    #[test]
    fn limit_handoff_readiness_boundary() {
        assert!(!ready(Some(42), 41));
        assert!(ready(Some(42), 42));
        assert!(ready(None, 1));
    }

    #[test]
    fn limit_handoff_create_relay_failure_keeps_key_and_deadline() {
        use crate::workflows::{Journal, JournalValue, StepResult, run_step};
        let recipe: Value =
            serde_json::from_str(include_str!("../../../workflows/limit-handoff.json")).unwrap();
        let source =
            crate::workflows::compile_workflow(recipe["source"].as_str().unwrap()).unwrap();
        let args = json!({"create":{"prompt":"exact","request_key":"original"},"reset_at_ms":0,"parent_ref":"parent"});
        for pending_first in [false, true] {
            let mut journal = Journal::new();
            let mut creates = 0;
            for _ in 0..14 {
                let step = run_step(&source, &journal, &args);
                let StepResult::Suspended(calls) = step else {
                    assert_eq!(step, StepResult::Completed(json!("escalated")));
                    break;
                };
                let call = &calls[0];
                let value = match call.kind.as_str() {
                    "state.get" => json!({"target":"owner","instance_ref":"instance"}),
                    "now" => json!(if creates == 1 { 100 } else { 900100 }),
                    "sleep" | "log" => Value::Null,
                    "mcp" if call.args["tool"] == "session_create" => {
                        assert_eq!(
                            call.args["args"],
                            json!({"prompt":"exact","request_key":"original","instance_ref":"instance"})
                        );
                        creates += 1;
                        assert!(creates <= 2);
                        if !pending_first || creates == 2 {
                            journal.insert(
                                call.key.clone(),
                                JournalValue::Err {
                                    ok: false,
                                    error: "gptadmin_unavailable".into(),
                                    rev: 0,
                                    issued_rev: 0,
                                },
                            );
                            continue;
                        }
                        json!({"effect":"pending"})
                    }
                    "mcp" if call.args["tool"] == "human_request_create" => {
                        assert_eq!(creates, 2);
                        assert_eq!(call.args["args"]["session_ref"], "parent");
                        json!({"request":{"request_id":"human"}})
                    }
                    _ => panic!("unexpected effect {call:?}"),
                };
                journal.insert(
                    call.key.clone(),
                    JournalValue::Ok {
                        ok: true,
                        value,
                        rev: 0,
                        issued_rev: 0,
                    },
                );
            }
            assert_eq!(
                run_step(&source, &journal, &args),
                StepResult::Completed(json!("escalated"))
            );
        }
    }

    #[test]
    fn limit_handoff_unknown_reset_warns_and_times_from_admission() {
        use crate::workflows::{Journal, JournalValue, StepResult, run_step};
        let recipe: Value =
            serde_json::from_str(include_str!("../../../workflows/limit-handoff.json")).unwrap();
        let source =
            crate::workflows::compile_workflow(recipe["source"].as_str().unwrap()).unwrap();
        let args = json!({"create":{"request_key":"limit-handoff:0:a"},"reset_at_ms":0});
        let mut journal = Journal::new();
        let mut warned = false;
        for _ in 0..9 {
            let StepResult::Suspended(calls) = run_step(&source, &journal, &args) else {
                panic!("expected a pending check")
            };
            let call = &calls[0];
            let value = match call.kind.as_str() {
                "state.get" => json!({"target":"owner","instance_ref":"instance"}),
                "now" => json!(1_000_000),
                "log" => {
                    warned = true;
                    Value::Null
                }
                "mcp" if call.args["tool"] == "session_create" => {
                    json!({"create":{"effect":"confirmed","session_ref":"child"}})
                }
                "mcp" if call.args["tool"] == "session_status" => {
                    json!({"session_ref":"child","callbacks":[]})
                }
                "sleep" => {
                    assert!(warned);
                    assert_eq!(call.args["value"], 30_000);
                    return;
                }
                _ => panic!("unexpected effect {call:?}"),
            };
            journal.insert(
                call.key.clone(),
                JournalValue::Ok {
                    ok: true,
                    value,
                    rev: 0,
                    issued_rev: 0,
                },
            );
        }
        panic!("no receipt wait");
    }

    #[test]
    fn limit_handoff_recipe_waits_for_exact_ack_or_escalates_once() {
        use crate::workflows::{Journal, JournalValue, StepResult, run_step};
        let recipe: serde_json::Value =
            serde_json::from_str(include_str!("../../../workflows/limit-handoff.json")).unwrap();
        let source =
            crate::workflows::compile_workflow(recipe["source"].as_str().unwrap()).unwrap();
        let args = json!({"create":{"prompt":"exact","request_key":"limit-handoff:42:a"},"reset_at_ms":42,"parent_ref":"cloud:p"});
        for (parent, state, expected) in [
            ("cloud:p", "acked", "delivered"),
            ("cloud:other", "acked", "escalated"),
            ("cloud:p", "unknown", "escalated"),
        ] {
            let mut journal = Journal::new();
            let mut effects = Vec::new();
            for _ in 0..10 {
                let step = run_step(&source, &journal, &args);
                let StepResult::Suspended(calls) = step else {
                    assert_eq!(step, StepResult::Completed(json!(expected)));
                    break;
                };
                assert_eq!(calls.len(), 1);
                let call = &calls[0];
                let value = match call.kind.as_str() {
                    "state.get" => json!({"target":"owner","instance_ref":"instance"}),
                    "now" => json!(if effects.len() < 2 { 40 } else { 900042 }),
                    "sleep" => {
                        assert_eq!(call.args["value"], 2);
                        json!(null)
                    }
                    "mcp" => {
                        let tool = call.args["tool"].as_str().unwrap();
                        effects.push(tool.to_owned());
                        match tool {
                            "session_create" => {
                                json!({"create":{"effect":"confirmed","session_ref":"child"}})
                            }
                            "session_status" => {
                                json!({"session_ref":"child","callbacks":[{"child":"child","parent":parent,"state":state}]})
                            }
                            "human_request_create" => json!({"request":{"request_id":"human"}}),
                            _ => panic!("{tool}"),
                        }
                    }
                    _ => panic!("{call:?}"),
                };
                journal.insert(
                    call.key.clone(),
                    JournalValue::Ok {
                        ok: true,
                        value,
                        rev: 0,
                        issued_rev: 0,
                    },
                );
            }
            assert_eq!(
                effects,
                if expected == "delivered" {
                    vec!["session_create", "session_status"]
                } else {
                    vec!["session_create", "session_status", "human_request_create"]
                }
            );
        }
    }
}
