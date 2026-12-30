//! Pure decisions of the chat tick: the observation a discovered chat gives `run_once`, the
//! asks that must be admitted again, and the ask receipt the tick receives. No I/O here; the
//! shell that reads tabs and admits runs is `tick_edge.rs`.
use super::{
    ask_delivery,
    ask_run::{self, RunView},
    cron,
    executor::{self, Step},
    leader_silent,
    live::Voice,
    roles::Reservation,
    tick::{Effect, Intent, Observation, Receipt},
    ChatRecord,
};
use crate::adapters::chatgpt::{
    passive::{ConversationSnapshot, PassiveError},
    autopilot_turn::Status,
    NormalizedMessage, Role,
};
use serde::Deserialize;

/// One configured account: the chat profile and account it reads, and the candidate roles
/// reserved for a chat that starts a run there. `callback` is the optional Claude thread.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Account {
    pub profile: String,
    pub account: String,
    pub worker: String,
    pub summarizer: String,
    pub leader: String,
    #[serde(default)]
    pub callback: Option<String>,
    /// Session transport: the herder instance whose sessions are the chats of this account.
    #[serde(default)]
    pub instance: Option<String>,
    /// The app the executor works through; every correction names it (`prompts::with_mention`).
    #[serde(default)]
    pub mention: Option<String>,
    /// The model every message of the autopilot to a browser chat names, and a chat the task moves to. None is herder's own default.
    #[serde(default)]
    pub model: Option<String>,
}

impl Account {
    pub fn reservation(&self) -> Reservation {
        Reservation {
            worker: self.worker.clone(),
            summarizer: self.summarizer.clone(),
            leader: self.leader.clone(),
        }
    }

    /// Pure: the roles of one chat. The chat is its own worker, so the chats of an account run side by side:
    /// they share only the summarizer and the leader, whose questions queue per session.
    pub fn chat_reservation(&self, chat: &str) -> Reservation {
        Reservation { worker: chat.to_owned(), ..self.reservation() }
    }

    /// Pure: how the messages to a chat of this account are written.
    pub fn voice(&self) -> Voice<'_> {
        Voice { mention: self.mention.as_deref(), model: self.model.as_deref(), seen: None }
    }
}

/// Pure: `Running` while the newest assistant message is still streaming; everything else is
/// `Ended`. Turn completion itself is decided by `classify_turn` from the messages.
pub fn status_of(messages: &[NormalizedMessage]) -> Status<'static> {
    match messages.last() {
        Some(last)
            if last.role == Role::Assistant
                && !(last.end_turn == Some(true)
                    && last.completion_status.as_deref() == Some("finished_successfully")) =>
        {
            Status::Running
        }
        _ => Status::Ended,
    }
}

pub fn is_ask(effect: &Effect) -> bool {
    matches!(effect, Effect::AskSummarizer { .. } | Effect::AskLeader { .. })
}

/// Pure: a pending ask that may be admitted now: it was never admitted (usually because its
/// session head was busy), or its last attempt ended known not sent and its pause is over (`ask_run::retry_due`).
pub fn redrive_asks(pending: &[Intent], runs: &[RunView], now_ms: u64) -> Vec<Step> {
    pending
        .iter()
        .filter(|intent| intent.receipt.is_none() && is_ask(&intent.effect))
        .filter_map(|intent| {
            let Some(latest) = ask_run::latest_attempt(runs, &intent.key) else {
                return Some(executor::step(intent));
            };
            if latest.phase != ask_run::Phase::Ended {
                return None;
            }
            if ask_delivery::delivery_of(latest.phase, &latest.dispatches) == ask_delivery::Delivery::Unknown {
                if super::unknown_ask::gave_up(&latest.result) {
                    return None;
                }
                let (absent, checked, state) = super::unknown_ask::look_state(&latest.result);
                return match super::unknown_ask::decide(
                    ask_run::attempt_of(latest),
                    absent,
                    checked.max(latest.updated_ms),
                    state,
                    now_ms,
                ) {
                    super::unknown_ask::Decision::Wait => None,
                    super::unknown_ask::Decision::Look
                    | super::unknown_ask::Decision::AskAgain
                    | super::unknown_ask::Decision::GiveUp => match &intent.effect {
                        Effect::AskSummarizer { session, prompt, .. } => Some(executor::reconcile(
                            intent,
                            session,
                            super::ask_queue::Role::Summarizer,
                            prompt,
                        )),
                        Effect::AskLeader { session, prompt, .. } => Some(executor::reconcile(
                            intent,
                            session,
                            super::ask_queue::Role::Leader,
                            prompt,
                        )),
                        _ => None,
                    },
                };
            }
            ask_run::retry_due(runs, &intent.key, now_ms).then(|| executor::step(intent))
        })
        .collect()
}

/// Pure: the asks of a chat to admit on this tick. A run a human is ending asks nothing more.
pub fn redrive(record: &ChatRecord, runs: &[RunView], now_ms: u64) -> Vec<Step> {
    if record.active.as_ref().is_some_and(|active| active.off_requested) {
        return Vec::new();
    }
    redrive_asks(&record.runtime.pending, runs, now_ms)
}

/// Pure: the first pending ask whose run completed, as the tick receipt for this sweep.
pub fn pick_receipt(pending: &[Intent], runs: &[RunView]) -> Option<Receipt> {
    pending
        .iter()
        .filter(|intent| intent.receipt.is_none() && is_ask(&intent.effect))
        .find_map(|intent| ask_run::receipt_for(runs, &intent.key))
}

/// Pure: maps one passive reading of a chat to the observation the tick consumes.
/// `Ok(None)` (no open tab) waits; a 429 backs off. Any other failure says nothing about the turn (the page is
/// busy with it, or another tool holds the tab): the chat waits too, and a run without progress ends by its own clock.
/// A leader that is silent for too long is answered for (`leader_silent`).
/// `entry_cursor` is the baseline's entry cursor of a chat with no cursor yet (`baseline::entry_for`).
#[allow(clippy::too_many_arguments)]
pub fn observe<'a>(
    record: &ChatRecord,
    reading: &'a Result<Option<ConversationSnapshot>, PassiveError>,
    roles: &'a Reservation,
    others: &'a [Reservation],
    callback: Option<&'a str>,
    runs: &[RunView],
    jitter_ms: u64,
    entry_cursor: Option<String>,
    declared: Option<super::declared::Brief<'a>>,
    now_ms: u64,
) -> Observation<'a> {
    match reading {
        Ok(Some(snapshot)) => Observation::View {
            snapshot,
            status: status_of(&snapshot.messages),
            roles,
            others,
            callback,
            receipt: pick_receipt(&record.runtime.pending, runs)
                .or_else(|| leader_silent::receipt(&record.runtime, runs, status_of(&snapshot.messages), now_ms)),
            entry_cursor,
            declared,
        },
        Ok(None) => Observation::Missing,
        Err(PassiveError::RateLimited(_)) => Observation::RateLimited {
            base_ms: cron::RATE_BASE_MS,
            cap_ms: cron::RATE_CAP_MS,
            jitter_ms,
        },
        Err(PassiveError::Transport | PassiveError::NoData | PassiveError::Duplicate | PassiveError::AccountChanged) => Observation::Missing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::autopilot::{
        ask_queue::{Ask, Role as AskRole},
        tick::Runtime,
        ChatRecord,
    };
    use crate::workflows::autopilot::{ask_run::ASK_WORKFLOW, production_edges::run_request_key};
    use serde_json::{json, Value};

    fn message(id: &str, role: Role, status: Option<&str>, end: Option<bool>) -> NormalizedMessage {
        NormalizedMessage {
            id: id.into(),
            role,
            text: format!("text {id}"),
            attachments: Vec::new(),
            create_time: None,
            model: None,
            phase: None,
            completion_status: status.map(str::to_owned),
            end_turn: end, tools: None, effort: None,
        }
    }

    fn intent(key: &str, effect: Effect, receipt: Option<&str>) -> Intent {
        Intent { key: key.into(), effect, receipt: receipt.map(str::to_owned), attempts: 0, handed: None }
    }

    fn ask_effect(session: &str) -> Effect {
        Effect::AskLeader { session: session.into(), result_id: "r".into(), prompt: "p".into() }
    }

    fn run(key: &str, phase: ask_run::Phase, result: Value) -> RunView {
        let ask = Ask { key: key.into(), session: "s".into(), role: AskRole::Leader, prompt: "p".into() };
        RunView {
            kind: "workflow".into(),
            request_key: run_request_key(ASK_WORKFLOW, key),
            phase,
            args: ask_run::ask_args(&ask, 1),
            result,
            dispatches: Vec::new(),
            updated_ms: 0,
        }
    }

    fn refused(key: &str, phase: ask_run::Phase, refusal: Value) -> RunView {
        RunView { dispatches: vec![json!({"dispatched": false, "refusal": refusal})], ..run(key, phase, Value::Null) }
    }

    fn reservation(worker: &str) -> Reservation {
        Reservation { worker: worker.into(), summarizer: "sum".into(), leader: "lead".into() }
    }

    #[test]
    fn autopilot_account_voice_carries_the_mention_and_the_model() {
        for (mention, model) in [(None, None), (Some("gptadmin"), None), (None, Some("medium")), (Some("gptadmin"), Some("medium"))] {
            let account: Account = serde_json::from_value(serde_json::json!({"profile": "p", "account": "a", "worker": "w",
                "summarizer": "s", "leader": "l", "mention": mention, "model": model}))
            .unwrap();
            assert_eq!((account.voice().mention, account.voice().model), (mention, model));
        }
    }

    #[test]
    fn autopilot_tick_loop_status_table() {
        let cases: [(&str, Vec<NormalizedMessage>, Status<'static>); 5] = [
            ("empty", vec![], Status::Ended),
            ("user last", vec![message("u", Role::User, None, None)], Status::Ended),
            (
                "assistant streaming",
                vec![message("u", Role::User, None, None), message("a", Role::Assistant, None, None)],
                Status::Running,
            ),
            (
                "assistant finished",
                vec![message("a", Role::Assistant, Some("finished_successfully"), Some(true))],
                Status::Ended,
            ),
            (
                "assistant finished without end turn",
                vec![message("a", Role::Assistant, Some("finished_successfully"), None)],
                Status::Running,
            ),
        ];
        for (name, messages, expected) in cases {
            assert_eq!(status_of(&messages), expected, "{name}");
        }
    }

    #[test]
    fn autopilot_tick_loop_redrive_table() {
        let pending = vec![
            intent("ask-behind", ask_effect("s"), None),
            intent("ask-open", ask_effect("s"), None),
            intent("ask-done", ask_effect("s"), None),
            intent("ask-ended", ask_effect("s"), None),
            intent("ask-answered", ask_effect("s"), Some("body")),
            intent("ask-not-sent", ask_effect("s"), None),
            intent("ask-unknown", ask_effect("s"), None),
            intent("pause", Effect::NotifyPaused("x".into()), None),
        ];
        let not_sent = json!({"code": "refused:mode_requires_idle", "effect": "none"});
        let unknown = json!({"code": "outcome_unknown", "effect": "unknown"});
        let runs = [
            run("ask-open", ask_run::Phase::Open, Value::Null),
            run("ask-done", ask_run::Phase::Completed, json!("answer")),
            run("ask-ended", ask_run::Phase::Ended, Value::Null),
            refused("ask-not-sent", ask_run::Phase::Ended, not_sent),
            refused("ask-unknown", ask_run::Phase::Ended, unknown),
        ];
        let keys = |steps: Vec<Step>| -> Vec<String> {
            steps
                .into_iter()
                .map(|step| match step {
                    Step::Enqueue(ask) => ask.key,
                    other => format!("{other:?}"),
                })
                .collect()
        };
        // Only a never-admitted ask, or one whose last attempt was known not sent, is admitted again.
        assert_eq!(
            keys(redrive_asks(&pending, &runs, 0)),
            vec!["ask-behind".to_string(), "ask-not-sent".to_string()],
        );
        // With no run at all, every unanswered ask is admitted again; answered asks and notices are not.
        assert_eq!(
            keys(redrive_asks(&pending, &[], 0)),
            vec!["ask-behind", "ask-open", "ask-done", "ask-ended", "ask-not-sent", "ask-unknown"],
        );
    }

    #[test]
    fn recorded_receipt_deadline_enters_role_chat_recovery_at_the_workflow_boundary() {
        let pending = [intent("done:1:0", ask_effect("leader"), None)];
        let dispatch = json!({
            "dispatched": true,
            "awaiting_receipt": true,
            "turn_id": null,
            "last_error": "delivery outcome unknown: receipt deadline elapsed"
        });
        let run = RunView {
            result: json!({"dispatch": {"ask": dispatch.clone()}}),
            dispatches: vec![dispatch],
            ..run("done:1:0", ask_run::Phase::Ended, Value::Null)
        };
        assert_eq!(
            redrive_asks(&pending, &[run], 60_000),
            vec![Step::Reconcile(Ask {
                key: "done:1:0".into(),
                session: "leader".into(),
                role: AskRole::Leader,
                prompt: "p".into(),
            })]
        );
    }

    #[test]
    fn autopilot_tick_loop_redrive_stops_with_the_run() {
        use crate::workflows::autopilot::{Active, Start};
        let start = Start { command_id: "c".into(), manual_key: "k".into(), hint: None, goal: None, preceding: Vec::new(), previous_answer: None, blocked_reason: None, moves: 0 };
        let runs = [refused("ask", ask_run::Phase::Ended, json!({"code": "adapter_refused", "effect": "none"}))];
        for (off_requested, expected) in [(false, 1), (true, 0)] {
            let mut record = ChatRecord::new("p", "c");
            record.active = Some(Active { start: start.clone(), off_requested, run_id: None });
            record.runtime.pending = vec![intent("ask", ask_effect("s"), None)];
            assert_eq!(redrive(&record, &runs, 0).len(), expected, "off_requested={off_requested}");
        }
    }

    #[test]
    fn autopilot_tick_loop_chats_of_an_account_have_their_own_worker() {
        let account = Account {
            profile: "p".into(), account: "a".into(), worker: "w".into(), summarizer: "sum".into(), leader: "lead".into(),
            callback: None, instance: None, mention: None, model: None,
        };
        assert_eq!(account.chat_reservation("chat"), reservation("chat"));
    }

    #[test]
    fn autopilot_tick_loop_pick_receipt_table() {
        let pending = vec![
            intent("first-open", ask_effect("s"), None),
            intent("second-done", ask_effect("s"), None),
            intent("answered", ask_effect("s"), Some("kept")),
        ];
        let runs = [
            run("first-open", ask_run::Phase::Open, Value::Null),
            run("second-done", ask_run::Phase::Completed, json!("x")),
            run("answered", ask_run::Phase::Completed, json!("y")),
        ];
        let got = |pending: &[Intent], runs: &[RunView]| pick_receipt(pending, runs).map(|receipt| (receipt.key, receipt.body));
        assert_eq!(got(&pending[..1], &runs[..1]), None, "none ready");
        assert_eq!(
            got(&pending, &runs),
            Some(("second-done".to_owned(), "x".to_owned())),
            "skips open and answered",
        );
        assert_eq!(got(&[], &runs), None, "no pending");
    }

    #[test]
    fn autopilot_tick_loop_observe_table() {
        let snapshot = ConversationSnapshot {
            messages: vec![message("a", Role::Assistant, Some("finished_successfully"), Some(true))],
            omitted: Some(false),
            contiguous_tail_start: None,
        };
        let record = ChatRecord::new("p", "c");
        let roles = reservation("w");
        let others: [Reservation; 0] = [];
        let read: Result<Option<ConversationSnapshot>, PassiveError> = Ok(Some(snapshot));
        let missing: Result<Option<ConversationSnapshot>, PassiveError> = Ok(None);
        let limited: Result<Option<ConversationSnapshot>, PassiveError> = Err(PassiveError::RateLimited(None));
        let broken: Result<Option<ConversationSnapshot>, PassiveError> = Err(PassiveError::Transport);
        let cases: [(&Result<Option<ConversationSnapshot>, PassiveError>, &str); 4] = [
            (&read, "view"),
            (&missing, "missing"),
            (&limited, "rate"),
            (&broken, "missing"),
        ];
        for (reading, expected) in cases {
            let observation = observe(&record, reading, &roles, &others, Some("t"), &[], 7, None, None, 0);
            let kind = match observation {
                Observation::View { status, callback, receipt, .. } => {
                    assert_eq!(status, Status::Ended);
                    assert_eq!(callback, Some("t"));
                    assert!(receipt.is_none());
                    "view"
                }
                Observation::Missing => "missing",
                Observation::RateLimited { base_ms, cap_ms, jitter_ms } => {
                    assert_eq!((base_ms, cap_ms, jitter_ms), (cron::RATE_BASE_MS, cron::RATE_CAP_MS, 7));
                    "rate"
                }
            };
            assert_eq!(kind, expected);
        }
    }

    #[test]
    fn autopilot_tick_loop_observe_hands_pending_answer_to_tick() {
        let mut record = ChatRecord::new("p", "c");
        record.runtime = Runtime {
            pending: vec![intent("ask", ask_effect("s"), None)],
            ..Runtime::default()
        };
        let roles = reservation("w");
        let reading: Result<Option<ConversationSnapshot>, PassiveError> = Ok(Some(ConversationSnapshot {
            messages: vec![],
            omitted: Some(false),
            contiguous_tail_start: None,
        }));
        let runs = [run("ask", ask_run::Phase::Completed, json!("done"))];
        match observe(&record, &reading, &roles, &[], None, &runs, 0, None, None, 0) {
            Observation::View { receipt: Some(receipt), .. } => {
                assert_eq!((receipt.key.as_str(), receipt.body.as_str()), ("ask", "done"));
            }
            _ => panic!("expected a view with the ask receipt"),
        }
    }
}
