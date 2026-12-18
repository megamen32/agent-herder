//! Pure decisions of the chat tick: the observation a discovered chat gives `run_once`, the
//! asks that must be admitted again, and the ask receipt the tick receives. No I/O here; the
//! shell that reads tabs and admits runs is `tick_edge.rs`.
use super::{
    ask_run::{self, RunView},
    cron,
    executor::{self, Step},
    roles::{self, Reservation},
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
}

impl Account {
    pub fn reservation(&self) -> Reservation {
        Reservation {
            worker: self.worker.clone(),
            summarizer: self.summarizer.clone(),
            leader: self.leader.clone(),
        }
    }
}

/// Pure: an absent value means no accounts. Entries need a profile, an account and three
/// distinct roles; a profile may appear only once, so each read maps to one account.
pub fn parse_accounts(raw: Option<&str>) -> Result<Vec<Account>, String> {
    let Some(raw) = raw else { return Ok(Vec::new()) };
    let accounts: Vec<Account> = serde_json::from_str(raw).map_err(|error| error.to_string())?;
    for (index, account) in accounts.iter().enumerate() {
        let blank = [&account.profile, &account.account].iter().any(|value| value.trim().is_empty());
        if blank {
            return Err(format!("account {index} needs a profile and an account"));
        }
        if !roles::roles_available(&account.reservation().roles(), &[]) {
            return Err(format!("account {index} needs three distinct roles"));
        }
        if accounts[..index].iter().any(|earlier| earlier.profile == account.profile) {
            return Err(format!("profile {} is configured twice", account.profile));
        }
    }
    Ok(accounts)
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

/// Pure: a pending ask with no run of its key at all has never been admitted, usually because
/// its session head was busy. Ended runs are not admitted again; the stall timeout handles them.
pub fn redrive_asks(pending: &[Intent], runs: &[RunView]) -> Vec<Step> {
    pending
        .iter()
        .filter(|intent| intent.receipt.is_none() && is_ask(&intent.effect))
        .filter(|intent| {
            !runs.iter().any(|run| ask_run::ask_of_run(run).is_some_and(|ask| ask.key == intent.key))
        })
        .map(executor::step)
        .collect()
}

/// Pure: the first pending ask whose run completed, as the tick receipt for this sweep.
pub fn pick_receipt(pending: &[Intent], runs: &[RunView]) -> Option<Receipt> {
    pending
        .iter()
        .filter(|intent| intent.receipt.is_none() && is_ask(&intent.effect))
        .find_map(|intent| ask_run::receipt_for(runs, &intent.key))
}

/// Pure: maps one passive reading of a chat to the observation the tick consumes.
/// `Ok(None)` (no open tab) waits; a 429 backs off; any other failure fails the chat.
pub fn observe<'a>(
    record: &ChatRecord,
    reading: &'a Result<Option<ConversationSnapshot>, PassiveError>,
    roles: &'a Reservation,
    others: &'a [Reservation],
    callback: Option<&'a str>,
    runs: &[RunView],
    jitter_ms: u64,
) -> Observation<'a> {
    match reading {
        Ok(Some(snapshot)) => Observation::View {
            snapshot,
            status: status_of(&snapshot.messages),
            roles,
            others,
            callback,
            receipt: pick_receipt(&record.runtime.pending, runs),
        },
        Ok(None) => Observation::Missing,
        Err(PassiveError::RateLimited) => Observation::RateLimited {
            base_ms: cron::RATE_BASE_MS,
            cap_ms: cron::RATE_CAP_MS,
            jitter_ms,
        },
        Err(_) => Observation::Failed,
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
            end_turn: end,
        }
    }

    fn intent(key: &str, effect: Effect, receipt: Option<&str>) -> Intent {
        Intent { key: key.into(), effect, receipt: receipt.map(str::to_owned) }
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
            args: ask_run::ask_args(&ask),
            result,
        }
    }

    fn reservation(worker: &str) -> Reservation {
        Reservation { worker: worker.into(), summarizer: "sum".into(), leader: "lead".into() }
    }

    #[test]
    fn autopilot_tick_loop_parse_accounts_table() {
        let good = r#"[{"profile":"p1","account":"a1","worker":"w","summarizer":"s","leader":"l"}]"#;
        let with_callback = r#"[{"profile":"p1","account":"a1","worker":"w","summarizer":"s","leader":"l","callback":"t1"}]"#;
        let cases: [(Option<&str>, Result<usize, ()>); 7] = [
            (None, Ok(0)),
            (Some(good), Ok(1)),
            (Some(with_callback), Ok(1)),
            (Some("not json"), Err(())),
            (Some(r#"[{"profile":" ","account":"a","worker":"w","summarizer":"s","leader":"l"}]"#), Err(())),
            (Some(r#"[{"profile":"p","account":"a","worker":"w","summarizer":"w","leader":"l"}]"#), Err(())),
            (Some(r#"[{"profile":"p","account":"a","worker":"w","summarizer":"s","leader":"l"},{"profile":"p","account":"b","worker":"w2","summarizer":"s2","leader":"l2"}]"#), Err(())),
        ];
        for (raw, expected) in cases {
            let parsed = parse_accounts(raw).map(|accounts| accounts.len()).map_err(|_| ());
            assert_eq!(parsed, expected, "{raw:?}");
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
            intent("pause", Effect::NotifyPaused("x".into()), None),
        ];
        let runs = [
            run("ask-open", ask_run::Phase::Open, Value::Null),
            run("ask-done", ask_run::Phase::Completed, json!("answer")),
            run("ask-ended", ask_run::Phase::Ended, Value::Null),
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
        // Only the ask that never got a run is admitted again.
        assert_eq!(keys(redrive_asks(&pending, &runs)), vec!["ask-behind".to_string()]);
        // With no run at all, every unanswered ask is admitted again; answered asks and notices are not.
        assert_eq!(
            keys(redrive_asks(&pending, &[])),
            vec!["ask-behind", "ask-open", "ask-done", "ask-ended"],
        );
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
        let limited: Result<Option<ConversationSnapshot>, PassiveError> = Err(PassiveError::RateLimited);
        let broken: Result<Option<ConversationSnapshot>, PassiveError> = Err(PassiveError::Transport);
        let cases: [(&Result<Option<ConversationSnapshot>, PassiveError>, &str); 4] = [
            (&read, "view"),
            (&missing, "missing"),
            (&limited, "rate"),
            (&broken, "failed"),
        ];
        for (reading, expected) in cases {
            let observation = observe(&record, reading, &roles, &others, Some("t"), &[], 7);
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
                Observation::Failed => "failed",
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
        match observe(&record, &reading, &roles, &[], None, &runs, 0) {
            Observation::View { receipt: Some(receipt), .. } => {
                assert_eq!((receipt.key.as_str(), receipt.body.as_str()), ("ask", "done"));
            }
            _ => panic!("expected a view with the ask receipt"),
        }
    }
}
