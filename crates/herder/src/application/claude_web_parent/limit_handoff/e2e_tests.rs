//! Drives the limit-handoff recipe from the event to the callback, against an in-memory relay.
//! The clock, the relay and workflow state are fakes: no process, socket or file is used.
use super::decide::WINDOW_MS;
use super::prepare;
use crate::workflows::{Journal, JournalValue, PendingCall, StepResult, compile_workflow, run_step};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const PARENT: &str = "claude-web:session_abc";
const RESET: u64 = 1_000_000;

fn ok(value: Value) -> JournalValue {
    JournalValue::Ok {
        ok: true,
        value,
        rev: 0,
        issued_rev: 0,
    }
}

fn err(error: &str) -> JournalValue {
    JournalValue::Err {
        ok: false,
        error: error.into(),
        rev: 0,
        issued_rev: 0,
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Attempt {
    at: u64,
    tool: String,
    args: Value,
}

#[derive(Default)]
struct Relay {
    now: u64,
    /// The relay refuses every call while `down.0 <= now < down.1`.
    down: (u64, u64),
    /// The relay refuses only `session_create` while `create_down.0 <= now < create_down.1`.
    create_down: (u64, u64),
    /// Number of `session_create` replies that stay queued (`effect: pending`) before the confirmed one.
    queued_creates: usize,
    /// The relay answers `session_create` with `gptadmin_deadline` while `create_timeout.0 <= now < create_timeout.1`.
    create_timeout: (u64, u64),
    /// The first `n` `session_create` calls answer `gptadmin_deadline`; the create was not admitted.
    create_timeouts_first: usize,
    /// The first `n` `session_create` calls answer `gptadmin_create_pending`: admitted, still starting.
    create_pending_first: usize,
    /// The first `n` `session_create` calls answer `gptadmin_create_not_sent`: nothing was sent, retry the same key.
    create_not_sent_first: usize,
    /// The first `session_create` answers `gptadmin_outcome_unknown`: it may exist and must not be repeated.
    create_outcome_unknown: bool,
    /// The first `human_request_create` answers `gptadmin_deadline` after storing the request.
    human_timeout_once: bool,
    /// `session_status` reports the callback as acked from this poll number on.
    acked_from_poll: usize,
    /// The first `human_request_create` is stored by the relay, but its response is lost.
    lose_human_ack_once: bool,
    state: BTreeMap<String, Value>,
    children: BTreeMap<String, String>,
    humans: BTreeMap<(String, String), (String, Value)>,
    /// Every relay call, including the ones refused during an outage.
    attempts: Vec<Attempt>,
    /// Escalation state as the relay first saw it on the first human request attempt.
    escalation_seen_by_first_human_attempt: Option<Value>,
}

impl Relay {
    fn new() -> Self {
        Self::with_route(json!({"target":"owner","instance_ref":"instance"}))
    }

    fn with_route(route: Value) -> Self {
        Self {
            state: BTreeMap::from([("route".to_owned(), route)]),
            ..Self::default()
        }
    }

    fn attempts_of(&self, tool: &str) -> Vec<&Attempt> {
        self.attempts.iter().filter(|a| a.tool == tool).collect()
    }

    fn is_down(&self, tool: &str) -> bool {
        let window = |(from, until): (u64, u64)| from <= self.now && self.now < until;
        window(self.down) || (tool == "session_create" && window(self.create_down))
    }

    fn answer(&mut self, call: &PendingCall) -> JournalValue {
        match call.kind.as_str() {
            "state.get" => ok(self
                .state
                .get(call.args["key"].as_str().unwrap())
                .cloned()
                .unwrap_or(Value::Null)),
            "state.set" => {
                self.state.insert(
                    call.args["key"].as_str().unwrap().to_owned(),
                    call.args["value"].clone(),
                );
                ok(Value::Null)
            }
            "decide" => ok(crate::workflows::native_decision(&call.args).unwrap()),
            "now" => ok(json!(self.now)),
            "sleep" => {
                self.now += call.args["value"].as_u64().unwrap();
                ok(Value::Null)
            }
            "log" => ok(Value::Null),
            "mcp" => self.relay(call.args["tool"].as_str().unwrap(), &call.args["args"]),
            other => panic!("unexpected effect {other}"),
        }
    }

    fn relay(&mut self, tool: &str, args: &Value) -> JournalValue {
        self.attempts.push(Attempt {
            at: self.now,
            tool: tool.to_owned(),
            args: args.clone(),
        });
        if tool == "human_request_create" && self.escalation_seen_by_first_human_attempt.is_none() {
            self.escalation_seen_by_first_human_attempt = self
                .state
                .iter()
                .find(|(k, _)| k.starts_with("escalation:"))
                .map(|(_, v)| v.clone());
        }
        if self.is_down(tool) {
            return err("gptadmin_unavailable");
        }
        match tool {
            "session_create" => self.create(args),
            "session_status" => self.status(args),
            "human_request_create" => self.human(args),
            other => panic!("unexpected relay tool {other}"),
        }
    }

    fn create(&mut self, args: &Value) -> JournalValue {
        let attempt = self.attempts_of("session_create").len();
        if attempt <= self.create_pending_first {
            return err("gptadmin_create_pending");
        }
        if attempt <= self.create_not_sent_first {
            return err("gptadmin_create_not_sent");
        }
        if std::mem::take(&mut self.create_outcome_unknown) {
            return err("gptadmin_outcome_unknown");
        }
        let (from, until) = self.create_timeout;
        if attempt <= self.create_timeouts_first || (from <= self.now && self.now < until) {
            return err("gptadmin_deadline");
        }
        // The current attempt is already recorded, so the first `queued_creates` attempts stay queued.
        if attempt <= self.queued_creates {
            return ok(json!({"effect": "pending"}));
        }
        let key = args["request_key"].as_str().unwrap().to_owned();
        let next = format!("child-{}", self.children.len() + 1);
        let child = self.children.entry(key).or_insert(next).clone();
        ok(json!({"create": {"effect": "confirmed", "session_ref": child}}))
    }

    fn status(&mut self, args: &Value) -> JournalValue {
        let child = args["session_ref"].as_str().unwrap().to_owned();
        let polls = self.attempts_of("session_status").len();
        let callbacks = if polls > self.acked_from_poll {
            json!([{"child": child, "parent": PARENT, "state": "acked"}])
        } else {
            json!([])
        };
        ok(json!({"session_ref": child, "callbacks": callbacks}))
    }

    /// Keyed like the owner store: the same scope and key return the stored request, never a second one.
    fn human(&mut self, args: &Value) -> JournalValue {
        let scope = (
            args["session_ref"].as_str().unwrap().to_owned(),
            args["request_key"].as_str().unwrap().to_owned(),
        );
        let id = match self.humans.get(&scope) {
            Some((id, stored)) if stored == args => id.clone(),
            Some(_) => return err("invalid_request"),
            None => {
                let id = format!("human-{}", self.humans.len() + 1);
                self.humans.insert(scope, (id.clone(), args.clone()));
                id
            }
        };
        if std::mem::take(&mut self.lose_human_ack_once) {
            return err("gptadmin_unavailable");
        }
        if std::mem::take(&mut self.human_timeout_once) {
            return err("gptadmin_deadline");
        }
        ok(json!({"request": {"request_id": id}}))
    }
}

fn recipe_source() -> String {
    let recipe: Value =
        serde_json::from_str(include_str!("../../../../workflows/limit-handoff.json")).unwrap();
    compile_workflow(recipe["source"].as_str().unwrap()).unwrap()
}

/// Replays the recipe one step at a time, answering each suspended effect from the fake relay.
fn drive(relay: &mut Relay, source: &str, args: &Value) -> Value {
    let mut journal = Journal::new();
    for _ in 0..5_000 {
        match run_step(source, &journal, args) {
            StepResult::Completed(value) => return value,
            StepResult::Suspended(calls) => {
                for call in calls {
                    let answer = relay.answer(&call);
                    journal.insert(call.key.clone(), answer);
                }
            }
            other => panic!("recipe did not suspend or complete: {other:?}"),
        }
    }
    panic!("recipe did not finish within the step budget");
}

fn handoff_args(event: &str, id: &str) -> Value {
    let event = json!({
        "event": event, "event_id": id, "brief": "finish the original task",
        "reset_at_ms": RESET,
        "parent": {"hostId": "claude-web", "harness": "claude", "nativeSessionId": "session_abc"},
    });
    prepare(event, None).unwrap().0
}

fn escalation_key(request_key: &str) -> String {
    format!("escalation:{request_key}")
}

const CREATE_QUESTION: &str =
    "Child creation still unconfirmed. Check the original create receipt before taking action.";
const MANUAL_QUESTION: &str =
    "Child create outcome is unknown and will not be repeated. Check the chat list manually: confirm whether the new chat exists, and reply with the result.";

#[test]
fn rate_limited_event_creates_child_waits_for_reset_and_delivers_on_ack() {
    let source = recipe_source();
    let mut relay = Relay {
        queued_creates: 2,
        acked_from_poll: 2,
        ..Relay::new()
    };
    let args = handoff_args("rate_limited", "evt-happy");
    assert_eq!(drive(&mut relay, &source, &args), json!("delivered"));

    let key = format!("limit-handoff:{RESET}:evt-happy");
    let creates = relay.attempts_of("session_create");
    assert_eq!(creates.len(), 3, "two queued replies, then the confirmed child");
    assert!(creates.iter().all(|a| a.args["request_key"] == key.as_str()), "one key throughout");
    assert_eq!(relay.children.len(), 1, "one child for one key");
    assert!(relay.attempts_of("human_request_create").is_empty(), "no escalation on the happy path");
    let polls = relay.attempts_of("session_status");
    assert_eq!(polls.len(), 3);
    assert!(
        polls.iter().all(|a| a.at >= RESET),
        "callbacks are polled only after reset: {polls:?}"
    );
}

#[test]
fn route_model_sets_omits_or_keeps_the_create_model_and_event_cannot_pick_it() {
    let source = recipe_source();
    let default_model = "opencodex/gpt-6.1-terra";
    for (route, expected) in [
        (json!({"target":"owner","instance_ref":"instance"}), Some(default_model)),
        (json!({"target":"owner","instance_ref":"instance","model":"chatgpt-maha"}), Some("chatgpt-maha")),
        (json!({"target":"owner","instance_ref":"instance","model":""}), None),
        (json!({"target":"owner","instance_ref":"instance","model":null}), None),
    ] {
        let mut relay = Relay::with_route(route.clone());
        // The event tries to pick a model; prepare ignores it and the route alone decides.
        let event = json!({
            "event": "rate_limited", "event_id": "evt-model", "brief": "finish the original task",
            "reset_at_ms": RESET, "model": "event-picked",
            "parent": {"hostId": "claude-web", "harness": "claude", "nativeSessionId": "session_abc"},
        });
        let args = prepare(event, None).unwrap().0;
        assert_eq!(drive(&mut relay, &source, &args), json!("delivered"), "{route}");
        let creates = relay.attempts_of("session_create");
        assert_eq!(creates.len(), 1, "{route}");
        assert_eq!(creates[0].args.get("model").and_then(Value::as_str), expected, "{route}");
        assert_eq!(creates[0].args["instance_ref"], "instance", "{route}");
    }
}

#[test]
fn outage_shorter_than_the_create_window_is_waited_out_without_escalation() {
    let source = recipe_source();
    let mut relay = Relay {
        down: (0, 300_000),
        ..Relay::new()
    };
    assert_eq!(
        drive(&mut relay, &source, &handoff_args("exhausted", "evt-short")),
        json!("delivered")
    );
    assert!(relay.attempts_of("human_request_create").is_empty());
    assert_eq!(relay.children.len(), 1);
}

#[test]
fn relay_down_at_create_deadline_persists_escalation_then_reconciles_by_key() {
    let source = recipe_source();
    let mut relay = Relay {
        down: (0, 2_000_000),
        ..Relay::new()
    };
    let args = handoff_args("rate_limited", "evt-down");
    assert_eq!(drive(&mut relay, &source, &args), json!("escalated"));

    let key = format!("limit-handoff:{RESET}:evt-down");
    let request = json!({"session_ref": PARENT, "request_key": format!("{key}:undelivered"), "question": CREATE_QUESTION});
    let humans = relay.attempts_of("human_request_create");
    assert!(humans.len() >= 2, "retried through the outage");
    assert!(humans[0].at >= RESET + WINDOW_MS, "escalates only at the create deadline");
    assert!(humans.iter().all(|a| a.args == request), "same key and question every time");
    assert_eq!(relay.humans.len(), 1, "no duplicate human request");
    assert_eq!(
        relay.escalation_seen_by_first_human_attempt,
        Some(json!({"status": "pending", "request": request})),
        "the escalation was persisted before the first relay attempt"
    );
    assert_eq!(
        relay.state[&escalation_key(&key)],
        json!({"status": "done", "request_id": "human-1"})
    );
}

#[test]
fn lost_human_response_is_reconciled_by_the_original_key_without_a_duplicate() {
    let source = recipe_source();
    // No child can be created before the deadline; the human request is stored, then its response is lost.
    let mut relay = Relay {
        create_down: (0, 2_000_000),
        lose_human_ack_once: true,
        ..Relay::new()
    };
    assert_eq!(
        drive(&mut relay, &source, &handoff_args("rate_limited", "evt-lost")),
        json!("escalated")
    );
    let humans = relay.attempts_of("human_request_create");
    assert_eq!(humans.len(), 2, "one lost response, one keyed retry");
    assert_eq!(humans[0].args, humans[1].args);
    assert_eq!(relay.humans.len(), 1, "the retry returns the stored request");
}

#[test]
fn relay_down_at_callback_deadline_persists_escalation_then_reconciles_by_key() {
    let source = recipe_source();
    // Admission happens at t=0 while the relay is up; the outage covers the callback window.
    let mut relay = Relay {
        down: (1, 2_000_000),
        ..Relay::new()
    };
    assert_eq!(
        drive(&mut relay, &source, &handoff_args("rate_limited", "evt-cb")),
        json!("escalated")
    );
    assert_eq!(relay.children.len(), 1);
    let polls = relay.attempts_of("session_status");
    assert_eq!(polls[0].at, RESET, "the first callback poll waits for reset");
    let key = format!("limit-handoff:{RESET}:evt-cb:undelivered");
    let humans = relay.attempts_of("human_request_create");
    assert!(humans.len() >= 2, "retried through the outage");
    assert!(humans[0].at >= RESET + WINDOW_MS, "escalates at the callback deadline");
    assert!(humans.iter().all(|a| a.args["session_ref"] == "child-1" && a.args["request_key"] == key.as_str()));
    assert_eq!(relay.humans.len(), 1);
}

#[test]
fn persisted_escalation_is_drained_on_restart_and_finished_ones_are_not_repeated() {
    let source = recipe_source();
    let key = format!("limit-handoff:{RESET}:evt-restart");
    let request = json!({"session_ref": PARENT, "request_key": format!("{key}:undelivered"), "question": CREATE_QUESTION});
    let mut relay = Relay {
        state: BTreeMap::from([
            ("route".to_owned(), json!({"target":"owner","instance_ref":"instance"})),
            (escalation_key(&key), json!({"status": "pending", "request": request})),
        ]),
        ..Relay::new()
    };
    let args = handoff_args("rate_limited", "evt-restart");
    assert_eq!(drive(&mut relay, &source, &args), json!("escalated"));
    assert!(relay.attempts_of("session_create").is_empty(), "no new create under a persisted escalation");
    assert_eq!(relay.attempts_of("human_request_create").len(), 1);

    let before = relay.attempts.len();
    assert_eq!(drive(&mut relay, &source, &args), json!("escalated"));
    assert_eq!(relay.attempts.len(), before, "a finished escalation is not sent again");
}

#[test]
fn create_deadline_is_retried_with_the_same_key_after_a_step_and_admitted() {
    let source = recipe_source();
    let mut relay = Relay {
        create_timeouts_first: 1,
        ..Relay::new()
    };
    assert_eq!(
        drive(&mut relay, &source, &handoff_args("rate_limited", "evt-deadline")),
        json!("delivered")
    );
    let key = format!("limit-handoff:{RESET}:evt-deadline");
    let creates = relay.attempts_of("session_create");
    assert_eq!(creates.len(), 2, "one timed-out create, then the admitted retry");
    assert!(creates.iter().all(|a| a.args["request_key"] == key.as_str()), "same key on retry");
    assert_eq!(creates[1].at - creates[0].at, 30_000, "the retry waits one normal step");
    assert_eq!(relay.children.len(), 1, "one child for one key");
    assert!(relay.attempts_of("human_request_create").is_empty(), "a timeout is not an escalation");
}

#[test]
fn create_deadline_persists_until_create_deadline_then_escalates_once() {
    let source = recipe_source();
    let mut relay = Relay {
        create_timeout: (0, 2_000_000),
        ..Relay::new()
    };
    let args = handoff_args("rate_limited", "evt-persist");
    assert_eq!(drive(&mut relay, &source, &args), json!("escalated"));

    let key = format!("limit-handoff:{RESET}:evt-persist");
    let deadline = RESET + WINDOW_MS;
    let creates = relay.attempts_of("session_create");
    assert!(creates.len() > 2, "retried on every step until the deadline");
    assert!(creates.iter().all(|a| a.args["request_key"] == key.as_str()), "one key throughout");
    assert!(creates.iter().all(|a| a.at <= deadline), "no create retry after the deadline");
    assert!(relay.children.is_empty(), "no child was admitted");

    let request = json!({"session_ref": PARENT, "request_key": format!("{key}:undelivered"), "question": CREATE_QUESTION});
    let humans = relay.attempts_of("human_request_create");
    assert_eq!(humans.len(), 1, "escalated once, no retry");
    assert!(humans[0].at >= deadline, "escalation starts at the create deadline");
    assert_eq!(humans[0].args, request);
    assert_eq!(relay.humans.len(), 1);
}

#[test]
fn human_request_deadline_is_retried_with_the_same_key() {
    let source = recipe_source();
    let mut relay = Relay {
        create_timeout: (0, 2_000_000),
        human_timeout_once: true,
        ..Relay::new()
    };
    assert_eq!(
        drive(&mut relay, &source, &handoff_args("rate_limited", "evt-human-deadline")),
        json!("escalated")
    );
    let humans = relay.attempts_of("human_request_create");
    assert_eq!(humans.len(), 2, "one timed-out response, one keyed retry");
    assert_eq!(humans[0].args, humans[1].args);
    assert_eq!(relay.humans.len(), 1, "the retry returns the stored request");
}

/// Gaps between consecutive attempts of one tool, in milliseconds.
fn gaps(attempts: &[&Attempt]) -> Vec<u64> {
    attempts.windows(2).map(|pair| pair[1].at - pair[0].at).collect()
}

#[test]
fn unsettled_create_retries_back_off_exponentially_capped_at_five_minutes() {
    let source = recipe_source();
    let mut relay = Relay {
        create_timeout: (0, u64::MAX),
        ..Relay::new()
    };
    let key = format!("limit-handoff:{RESET}:evt-backoff");
    assert_eq!(
        drive(&mut relay, &source, &handoff_args("rate_limited", "evt-backoff")),
        json!("escalated")
    );
    let creates = relay.attempts_of("session_create");
    assert_eq!(
        gaps(&creates),
        vec![30_000, 60_000, 120_000, 240_000, 300_000, 300_000, 300_000, 300_000, 250_000],
        "30s doubling to the 300s cap, the last wait clipped to the create deadline"
    );
    assert_eq!(creates.last().unwrap().at, RESET + WINDOW_MS, "the last retry is at the deadline");
    assert!(creates.iter().all(|a| a.args["request_key"] == key.as_str()), "one key throughout");
    assert!(relay.children.is_empty(), "no child was admitted");
    assert_eq!(relay.attempts_of("human_request_create").len(), 1, "escalated once");
}

#[test]
fn callback_status_polls_back_off_while_the_status_read_is_unavailable() {
    let source = recipe_source();
    let mut relay = Relay {
        down: (RESET, u64::MAX),
        ..Relay::new()
    };
    assert_eq!(
        drive(&mut relay, &source, &handoff_args("rate_limited", "evt-poll-backoff")),
        json!("warning: escalation persisted; reconcile on the next recovery"),
        "the relay is down for the escalation too, so it is persisted, not sent"
    );
    let polls = relay.attempts_of("session_status");
    assert_eq!(
        gaps(&polls),
        vec![30_000, 60_000, 120_000, 240_000, 300_000, 150_000],
        "status reads back off, the last wait clipped to the callback window"
    );
    assert_eq!(polls.last().unwrap().at, RESET + WINDOW_MS, "the last poll is at the callback deadline");
}

#[test]
fn create_pending_is_retried_with_the_same_key_and_backoff_until_admitted() {
    let source = recipe_source();
    let mut relay = Relay {
        create_pending_first: 2,
        ..Relay::new()
    };
    let args = handoff_args("rate_limited", "evt-pending");
    assert_eq!(drive(&mut relay, &source, &args), json!("delivered"));

    let key = format!("limit-handoff:{RESET}:evt-pending");
    let creates = relay.attempts_of("session_create");
    assert_eq!(gaps(&creates), vec![30_000, 60_000], "pending replies back off like unsettled ones");
    assert!(creates.iter().all(|a| a.args["request_key"] == key.as_str()), "same key on every retry");
    assert_eq!(relay.children.len(), 1, "one child for one key");
    assert!(relay.attempts_of("human_request_create").is_empty(), "pending is not an escalation");
}

#[test]
fn create_not_sent_is_retried_with_the_same_key_and_backoff_never_failed() {
    let source = recipe_source();
    let mut relay = Relay {
        create_not_sent_first: 2,
        ..Relay::new()
    };
    assert_eq!(
        drive(&mut relay, &source, &handoff_args("rate_limited", "evt-not-sent")),
        json!("delivered")
    );
    let key = format!("limit-handoff:{RESET}:evt-not-sent");
    let creates = relay.attempts_of("session_create");
    assert_eq!(gaps(&creates), vec![30_000, 60_000], "no-send replies back off like unsettled ones");
    assert!(creates.iter().all(|a| a.args["request_key"] == key.as_str()), "same key on every retry");
    assert_eq!(relay.children.len(), 1, "one child for one key");
    assert!(relay.attempts_of("human_request_create").is_empty(), "no-send is not an escalation");
}

#[test]
fn unknown_create_outcome_is_never_repeated_and_escalates_for_manual_confirmation() {
    let source = recipe_source();
    let mut relay = Relay {
        create_outcome_unknown: true,
        ..Relay::new()
    };
    let args = handoff_args("rate_limited", "evt-unknown");
    assert_eq!(drive(&mut relay, &source, &args), json!("escalated"));

    let key = format!("limit-handoff:{RESET}:evt-unknown:undelivered");
    assert_eq!(relay.attempts_of("session_create").len(), 1, "an unknown outcome is not repeated");
    let humans = relay.attempts_of("human_request_create");
    assert_eq!(humans.len(), 1, "escalated once");
    assert_eq!(humans[0].at, 0, "escalates at once, not at the create deadline");
    assert_eq!(
        humans[0].args,
        json!({"session_ref": PARENT, "request_key": key, "question": MANUAL_QUESTION})
    );
    assert_eq!(
        relay.state[&escalation_key(&format!("limit-handoff:{RESET}:evt-unknown"))],
        json!({"status": "done", "request_id": "human-1"})
    );
}
