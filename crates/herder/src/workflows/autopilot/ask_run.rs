//! Pure decisions for autopilot Enqueue steps: which standalone `agent.ask` run an ask maps to,
//! whether its session head may start, and how a finished run becomes a tick receipt.
//! The edge that admits and reads those runs is `production_ask.rs`.
use super::{
    ask_delivery::{self, Delivery},
    ask_queue::{self, Ask, Queue, Role},
    chat_run,
    executor,
    production_edges::run_request_key,
    tick::Receipt,
};
use crate::application::automation_jobs::JobState;
use crate::mcp::catalog::DeliveryMode;
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Label of the admitted run; its request key is `{ASK_WORKFLOW}:manual:{digest(ask key)}`.
pub const ASK_WORKFLOW: &str = "autopilot-ask";
/// Guest body of the run: one `ask` to the role session of the run, answer as the run result.
/// The parameter is typed: the workflow compiler rejects an implicit `any` (TS7006), so an
/// untyped body would never be admitted.
pub const ASK_SOURCE: &str = "export default async function main(args: { prompt: string; session: string }) {\n  return await ask(args.prompt, { session: args.session });\n}\n";
pub const BEHIND: &str = "ask waits behind the session head; not admitted";
/// When a not-sent ask is admitted again: minutes since its first attempt ended, one entry per retry.
/// The first ones follow the minute ticks, the later ones are spread over the time a run may live without
/// progress (`tick::PROGRESS_TIMEOUT_S`), which these retries never prolong.
pub const RETRY_AT_MIN: [u64; 8] = [0, 1, 3, 7, 12, 17, 22, 27];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Queued, running, waiting or cancelling: the session stays busy.
    Open,
    Completed,
    /// Failed or cancelled: the session is free and there is no answer.
    Ended,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RunView {
    pub kind: String,
    pub request_key: String,
    pub phase: Phase,
    pub args: Value,
    pub result: Value,
    /// The dispatch entries of every delivery this run made (`result.dispatch`), empty when none.
    pub dispatches: Vec<Value>,
    /// The last change of the run; for an ended run, when it ended.
    pub updated_ms: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Admit {
    Now,
    Behind,
}

pub fn phase(state: &JobState) -> Phase {
    match state {
        JobState::Completed => Phase::Completed,
        JobState::Failed | JobState::Cancelled => Phase::Ended,
        _ => Phase::Open,
    }
}

/// Pure: how an ask's send is delivered. A new ask into a cold or busy role chat queues behind
/// the chat's own turn (`start` needs an idle chat). A continuation keeps `current`, as before.
pub fn send_mode(autopilot: bool, continuing: bool) -> DeliveryMode {
    match (autopilot, continuing) {
        (_, true) => DeliveryMode::Current,
        (true, false) => DeliveryMode::Queue,
        (false, false) => DeliveryMode::Start,
    }
}

/// Pure: the manual key of attempt `attempt`. Attempt 1 keeps the ask key, so runs admitted
/// before attempts existed keep their identity.
pub fn run_key(ask_key: &str, attempt: u32) -> String {
    if attempt <= 1 { ask_key.to_owned() } else { format!("{ask_key}:attempt:{attempt}") }
}

/// Pure: how the request key of every ask run begins.
pub fn request_prefix() -> String {
    format!("{ASK_WORKFLOW}:manual:")
}

/// Pure: the attempt a run was admitted as; a run without the field is attempt 1.
pub fn attempt_of(run: &RunView) -> u32 {
    run.args["autopilot_attempt"].as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(1)
}

pub fn role_name(role: &Role) -> &'static str {
    match role {
        Role::Summarizer => "summarizer",
        Role::Leader => "leader",
    }
}

fn role_from_name(name: &str) -> Option<Role> {
    match name {
        "summarizer" => Some(Role::Summarizer),
        "leader" => Some(Role::Leader),
        _ => None,
    }
}

/// Args of the admitted run of `attempt`. The run's manual key is `run_key(ask.key, attempt)`.
pub fn ask_args(ask: &Ask, attempt: u32) -> Value {
    json!({
        "autopilot_ask": ask.key,
        "autopilot_attempt": attempt,
        "session": ask.session,
        "role": role_name(&ask.role),
        "prompt": ask.prompt,
    })
}

/// Pure: whether a job is an admitted autopilot ask, read from its kind, request key and args.
pub fn is_ask_job(kind: &str, request_key: &str, args: &Value) -> bool {
    let run = RunView {
        kind: kind.to_owned(),
        request_key: request_key.to_owned(),
        phase: Phase::Open,
        args: args.clone(),
        result: Value::Null,
        dispatches: Vec::new(),
        updated_ms: 0,
    };
    ask_of_run(&run).is_some()
}

/// The ask a run was admitted for, if the run is an autopilot ask.
pub fn ask_of_run(run: &RunView) -> Option<Ask> {
    if run.kind != "workflow" {
        return None;
    }
    let key = run.args["autopilot_ask"].as_str().filter(|key| !key.is_empty())?;
    if run.request_key != run_request_key(ASK_WORKFLOW, &run_key(key, attempt_of(run))) {
        return None;
    }
    Some(Ask {
        key: key.to_owned(),
        session: run.args["session"].as_str()?.to_owned(),
        role: role_from_name(run.args["role"].as_str()?)?,
        prompt: run.args["prompt"].as_str()?.to_owned(),
    })
}

/// Pure: the key of the chat run that asked: a tick keys its asks `{run key}:{record version}:{index}`.
fn asking_run(ask_key: &str) -> Option<&str> {
    let mut parts = ask_key.rsplitn(3, ':');
    let numbered = |part: Option<&str>| part.is_some_and(|part| part.parse::<u64>().is_ok());
    (numbered(parts.next()) && numbered(parts.next())).then(|| parts.next()).flatten()
}

/// Pure: the request keys of the chat runs with an open question, each once.
pub fn asking_runs(runs: &[RunView]) -> BTreeSet<String> {
    runs.iter()
        .filter(|run| run.phase == Phase::Open)
        .filter_map(ask_of_run)
        .filter_map(|ask| asking_run(&ask.key).map(chat_run::request_key))
        .collect()
}

/// Pure: whether the chat run that asked is over, so nobody waits for the answer. A run without a job is not
/// over: the first ask of a run may be admitted before the run itself.
fn abandoned(runs: &[RunView], ask: &Ask) -> bool {
    asking_run(&ask.key).map(chat_run::request_key).is_some_and(|key| {
        runs.iter().any(|run| run.kind == "workflow" && run.request_key == key && run.phase != Phase::Open)
    })
}

/// The open asks in admission order, as the per-session queue. A conflicting duplicate key is
/// skipped: the first admitted entry keeps its place. An open ask of a run that is over holds nobody back.
pub fn open_queue(runs: &[RunView]) -> Queue {
    runs.iter()
        .filter(|run| run.phase == Phase::Open)
        .filter_map(ask_of_run)
        .filter(|ask| !abandoned(runs, ask))
        .fold(Queue::default(), |queue, ask| ask_queue::enqueue(&queue, ask).unwrap_or(queue))
}

/// An ask may start only when it heads its session. Re-enqueueing an identical ask is idempotent.
pub fn admit(open: &Queue, ask: &Ask) -> Result<Admit, &'static str> {
    let queue = ask_queue::enqueue(open, ask.clone())?;
    Ok(if executor::owns_turn(&queue, &ask.session, &ask.key) {
        Admit::Now
    } else {
        Admit::Behind
    })
}

fn answer_text(value: &Value) -> String {
    value.as_str().map_or_else(|| value.to_string(), str::to_owned)
}

/// The runs of the ask `key`, one per attempt.
fn attempts<'a>(runs: &'a [RunView], key: &str) -> impl Iterator<Item = &'a RunView> {
    let key = key.to_owned();
    runs.iter().filter(move |run| ask_of_run(run).is_some_and(|ask| ask.key == key))
}

/// Pure: the newest attempt of the ask `key`, if it was ever admitted.
pub fn latest_attempt<'a>(runs: &'a [RunView], key: &str) -> Option<&'a RunView> {
    attempts(runs, key).max_by_key(|run| attempt_of(run))
}

/// Pure: the next attempt under the existing counter. An ambiguous delivery may
/// advance only when a fresh chat look authorized this exact failed attempt.
pub fn next_attempt(runs: &[RunView], key: &str) -> Option<u32> {
    next_attempt_after_look(runs, key, None)
}

pub fn next_attempt_after_look(runs: &[RunView], key: &str, looked: Option<u32>) -> Option<u32> {
    match latest_attempt(runs, key) {
        None if looked.is_none() => Some(1),
        Some(run) if looked == Some(attempt_of(run))
            && super::unknown_ask::Recovery::for_attempt(None, key, run).is_some() =>
        {
            attempt_of(run).checked_add(1).filter(|next| *next <= super::unknown_ask::MAX_ATTEMPT)
        }
        Some(run) if looked.is_none()
            && ask_delivery::delivery_of(run.phase, &run.dispatches) == Delivery::NotSent =>
        {
            attempt_of(run).checked_add(1).filter(|next| retry_at_min(*next).is_some())
        }
        _ => None,
    }
}

/// Pure: the minute, counted from the end of the first attempt, at which `attempt` may be admitted.
fn retry_at_min(attempt: u32) -> Option<u64> {
    RETRY_AT_MIN.get(usize::try_from(attempt.checked_sub(2)?).ok()?).copied()
}

/// Pure: how many minutes the next attempt of a not-sent ask still waits; 0 when it may go now.
pub fn retry_wait_min(runs: &[RunView], key: &str, now_ms: u64) -> u64 {
    let first_ended = attempts(runs, key).map(|run| run.updated_ms).min().unwrap_or(now_ms);
    let due_ms = next_attempt(runs, key).and_then(retry_at_min).map_or(0, |minute| first_ended.saturating_add(minute * 60_000));
    due_ms.saturating_sub(now_ms).div_ceil(60_000)
}

/// Pure: whether the ask `key` may be admitted on this tick.
pub fn retry_due(runs: &[RunView], key: &str, now_ms: u64) -> bool {
    next_attempt(runs, key).is_some() && retry_wait_min(runs, key, now_ms) == 0
}

/// The receipt for the ask `key`, once one of its attempts completed. Open and ended attempts yield nothing.
pub fn receipt_for(runs: &[RunView], key: &str) -> Option<Receipt> {
    attempts(runs, key)
        .find(|run| run.phase == Phase::Completed)
        .map(|run| Receipt { key: key.to_owned(), body: answer_text(&run.result) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(key: &str, session: &str, role: Role) -> Ask {
        Ask { key: key.into(), session: session.into(), role, prompt: format!("p-{key}") }
    }

    fn run_of(ask: &Ask, phase: Phase, result: Value) -> RunView {
        RunView {
            kind: "workflow".into(),
            request_key: run_request_key(ASK_WORKFLOW, &ask.key),
            phase,
            args: ask_args(ask, 1),
            result,
            dispatches: Vec::new(),
            updated_ms: 0,
        }
    }

    #[test]
    fn autopilot_ask_run_args_table() {
        let cases = [
            (ask("k1", "s", Role::Summarizer), "summarizer"),
            (ask("k2", "t", Role::Leader), "leader"),
        ];
        for (item, role) in cases {
            let args = ask_args(&item, 1);
            assert_eq!(args["autopilot_ask"], item.key);
            assert_eq!(args["session"], item.session);
            assert_eq!(args["role"], role);
            assert_eq!(args["prompt"], item.prompt);
            assert_eq!(ask_of_run(&run_of(&item, Phase::Open, Value::Null)), Some(item));
        }
    }

    #[test]
    fn autopilot_ask_run_identity_table() {
        let item = ask("k", "s", Role::Leader);
        let good = run_of(&item, Phase::Open, Value::Null);
        let cases: [(&str, RunView, bool); 4] = [
            ("good", good.clone(), true),
            ("other kind", RunView { kind: "native".into(), ..good.clone() }, false),
            ("foreign request key", RunView { request_key: "autopilot-ask:manual:x".into(), ..good.clone() }, false),
            ("no ask arg", RunView { args: json!({"prompt": "p"}), ..good.clone() }, false),
        ];
        for (name, run, expected) in cases {
            assert_eq!(ask_of_run(&run).is_some(), expected, "{name}");
        }
    }

    #[test]
    fn autopilot_ask_run_phase_table() {
        let cases = [
            (JobState::Queued, Phase::Open),
            (JobState::Running, Phase::Open),
            (JobState::Waiting, Phase::Open),
            (JobState::Cancelling, Phase::Open),
            (JobState::Interrupted, Phase::Open),
            (JobState::Completed, Phase::Completed),
            (JobState::Failed, Phase::Ended),
            (JobState::Cancelled, Phase::Ended),
        ];
        for (state, expected) in cases {
            assert_eq!(phase(&state), expected, "{state:?}");
        }
    }

    #[test]
    fn autopilot_ask_run_open_queue_skips_ended_and_foreign_runs() {
        let a = ask("a", "shared", Role::Summarizer);
        let b = ask("b", "shared", Role::Leader);
        let c = ask("c", "other", Role::Leader);
        let runs = [
            run_of(&a, Phase::Completed, json!("done")),
            run_of(&b, Phase::Open, Value::Null),
            RunView { kind: "native".into(), ..run_of(&c, Phase::Open, Value::Null) },
            run_of(&c, Phase::Open, Value::Null),
        ];
        let queue = open_queue(&runs);
        assert_eq!(ask_queue::next(&queue, "shared"), Some(&b));
        assert_eq!(ask_queue::next(&queue, "other"), Some(&c));
        assert_eq!(queue.entries.len(), 2);
    }

    #[test]
    fn autopilot_ask_run_names_each_chat_run_with_an_open_question_once() {
        let asked = |key: &str, phase| run_of(&Ask { key: key.into(), session: "s".into(), role: Role::Leader, prompt: "p".into() }, phase, Value::Null);
        let runs = [
            asked("autopilot:a:1:0", Phase::Open),
            asked("autopilot:a:2:0", Phase::Open),
            asked("autopilot:b:1:0", Phase::Completed),
            asked("no-run", Phase::Open),
        ];
        assert_eq!(asking_runs(&runs), BTreeSet::from([chat_run::request_key("autopilot:a")]));
        assert!(runs.iter().all(|run| run.request_key.starts_with(&request_prefix())));
    }

    #[test]
    fn autopilot_ask_run_queue_skips_the_asks_of_ended_runs() {
        let of_a = ask("autopilot:a:12:0", "shared", Role::Summarizer);
        let of_b = ask("autopilot:b:3:0", "shared", Role::Leader);
        let chat = |phase| RunView { request_key: chat_run::request_key("autopilot:a"), args: Value::Null, ..run_of(&of_a, phase, Value::Null) };
        let asks = [run_of(&of_a, Phase::Open, Value::Null), run_of(&of_b, Phase::Open, Value::Null)];
        let cases = [
            ("not admitted yet", None, &of_a),
            ("live", Some(Phase::Open), &of_a),
            ("stopped", Some(Phase::Ended), &of_b),
            ("completed", Some(Phase::Completed), &of_b),
        ];
        for (name, phase, head) in cases {
            let runs: Vec<RunView> = asks.iter().cloned().chain(phase.map(chat)).collect();
            assert_eq!(ask_queue::next(&open_queue(&runs), "shared"), Some(head), "{name}");
        }
    }

    #[test]
    fn autopilot_ask_run_asking_run_table() {
        let cases = [("autopilot:a:12:0", Some("autopilot:a")), ("autopilot:a:finish", None), ("autopilot:a:x:0", None), ("7:0", None), ("k", None)];
        for (key, run) in cases {
            assert_eq!(asking_run(key), run, "{key}");
        }
    }

    #[test]
    fn autopilot_ask_run_admit_table() {
        let head = ask("h", "s", Role::Summarizer);
        let open = ask_queue::enqueue(&Queue::default(), head.clone()).unwrap();
        let cases: [(&str, Queue, Ask, Result<Admit, &str>); 6] = [
            ("empty queue", Queue::default(), ask("n", "s", Role::Leader), Ok(Admit::Now)),
            ("behind head", open.clone(), ask("n", "s", Role::Leader), Ok(Admit::Behind)),
            ("other session", open.clone(), ask("n", "t", Role::Leader), Ok(Admit::Now)),
            ("head again", open.clone(), head.clone(), Ok(Admit::Now)),
            ("key conflict", open.clone(), ask("h", "t", Role::Leader), Err("ask key conflict")),
            ("missing identity", Queue::default(), ask("", "s", Role::Leader), Err("missing ask identity")),
        ];
        for (name, queue, item, expected) in cases {
            assert_eq!(admit(&queue, &item), expected, "{name}");
        }
    }

    #[test]
    fn autopilot_ask_run_receipt_table() {
        let item = ask("k", "s", Role::Leader);
        let other = ask("z", "s", Role::Leader);
        let cases: [(&str, Vec<RunView>, Option<Receipt>); 5] = [
            (
                "completed text",
                vec![run_of(&item, Phase::Completed, json!("answer"))],
                Some(Receipt { key: "k".into(), body: "answer".into() }),
            ),
            (
                "completed object",
                vec![run_of(&item, Phase::Completed, json!({"v": 1}))],
                Some(Receipt { key: "k".into(), body: "{\"v\":1}".into() }),
            ),
            ("still open", vec![run_of(&item, Phase::Open, Value::Null)], None),
            ("failed", vec![run_of(&item, Phase::Ended, Value::Null)], None),
            ("no run", vec![run_of(&other, Phase::Completed, json!("x"))], None),
        ];
        for (name, runs, expected) in cases {
            let got = receipt_for(&runs, "k").map(|receipt| (receipt.key, receipt.body));
            let want = expected.map(|receipt| (receipt.key, receipt.body));
            assert_eq!(got, want, "{name}");
        }
    }

    fn attempt(item: &Ask, number: u32, phase: Phase, dispatches: Vec<Value>) -> RunView {
        RunView {
            kind: "workflow".into(),
            request_key: run_request_key(ASK_WORKFLOW, &run_key(&item.key, number)),
            phase,
            args: ask_args(item, number),
            result: Value::Null,
            dispatches,
            updated_ms: 0,
        }
    }

    fn not_sent() -> Value {
        json!({"dispatched": false, "refusal": {"code": "delivery_refused", "effect": "none", "reason": "mode_requires_idle"}})
    }

    fn unknown() -> Value {
        json!({"dispatched": false, "refusal": {"code": "outcome_unknown", "effect": "unknown"}})
    }

    fn landed() -> Value {
        json!({"dispatched": true, "refusal": null, "turn_id": "t1"})
    }

    #[test]
    fn autopilot_ask_run_send_mode_table() {
        let cases = [
            (false, false, DeliveryMode::Start),
            (false, true, DeliveryMode::Current),
            (true, false, DeliveryMode::Queue),
            (true, true, DeliveryMode::Current),
        ];
        for (autopilot, continuing, expected) in cases {
            assert_eq!(send_mode(autopilot, continuing), expected, "autopilot={autopilot} continuing={continuing}");
        }
    }

    #[test]
    fn autopilot_ask_run_attempt_keys_table() {
        let item = ask("k", "s", Role::Leader);
        let cases = [(1, "k"), (2, "k:attempt:2"), (3, "k:attempt:3")];
        for (number, key) in cases {
            assert_eq!(run_key(&item.key, number), key, "attempt {number}");
            let run = attempt(&item, number, Phase::Open, Vec::new());
            assert_eq!(ask_of_run(&run), Some(item.clone()), "attempt {number} identity");
            assert_eq!(attempt_of(&run), number);
        }
        let legacy = RunView { args: json!({"autopilot_ask": "k", "session": "s", "role": "leader", "prompt": "p"}), ..attempt(&item, 1, Phase::Open, Vec::new()) };
        assert_eq!(attempt_of(&legacy), 1, "a run admitted before attempts existed is attempt 1");
    }

    #[test]
    fn autopilot_ask_run_next_attempt_table() {
        let item = ask("k", "s", Role::Leader);
        let cases: [(&str, Vec<RunView>, Option<u32>); 10] = [
            ("never admitted", vec![], Some(1)),
            ("first attempt open", vec![attempt(&item, 1, Phase::Open, vec![])], None),
            ("first attempt completed", vec![attempt(&item, 1, Phase::Completed, vec![])], None),
            ("first attempt not sent", vec![attempt(&item, 1, Phase::Ended, vec![not_sent()])], Some(2)),
            ("second attempt not sent", vec![
                attempt(&item, 1, Phase::Ended, vec![not_sent()]),
                attempt(&item, 2, Phase::Ended, vec![not_sent()]),
            ], Some(3)),
            ("last attempt not sent", (1..=9).map(|n| attempt(&item, n, Phase::Ended, vec![not_sent()])).collect(), None),
            ("unknown outcome is never resent", vec![attempt(&item, 1, Phase::Ended, vec![unknown()])], None),
            ("ended without delivery is never resent", vec![attempt(&item, 1, Phase::Ended, vec![])], None),
            (
                "refused then landed in the same run is never resent",
                vec![attempt(&item, 1, Phase::Ended, vec![not_sent(), landed()])],
                None,
            ),
            (
                "refused then unknown in the same run is never resent",
                vec![attempt(&item, 1, Phase::Ended, vec![not_sent(), unknown()])],
                None,
            ),
        ];
        for (name, runs, expected) in cases {
            assert_eq!(next_attempt(&runs, "k"), expected, "{name}");
        }
    }

    #[test]
    fn autopilot_ask_run_retry_time_table() {
        let item = ask("k", "s", Role::Leader);
        let ended = 1_000_000;
        // Attempts 1..=n ended without a send, each `gap` minutes after the previous one.
        let refused = |n: u32, gap: u64| -> Vec<RunView> {
            (1..=n).map(|i| RunView { updated_ms: ended + u64::from(i - 1) * gap * 60_000, ..attempt(&item, i, Phase::Ended, vec![not_sent()]) }).collect()
        };
        let cases: [(&str, Vec<RunView>, u64, bool, u64); 9] = [
            ("never admitted", vec![], 0, true, 0),
            ("right after the first refusal", refused(1, 0), 0, true, 0),
            ("third attempt a minute later", refused(2, 0), 0, false, 60_000),
            ("third attempt is due", refused(2, 0), 60_000, true, 0),
            ("the time counts from the first refusal", refused(3, 1), 3 * 60_000, true, 0),
            ("a part of a minute is a minute", refused(4, 0), 6 * 60_000 + 1, false, 60_000),
            ("all attempts used", refused(9, 0), 90 * 60_000, false, 0),
            ("open attempt", vec![attempt(&item, 1, Phase::Open, vec![])], 60_000, false, 0),
            ("unknown outcome", vec![attempt(&item, 1, Phase::Ended, vec![unknown()])], 90 * 60_000, false, 0),
        ];
        for (name, runs, after_ms, due, wait_ms) in cases {
            assert_eq!(retry_due(&runs, "k", ended + after_ms), due, "{name}");
            assert_eq!(retry_wait_min(&runs, "k", ended + after_ms) * 60_000, wait_ms, "{name}");
        }
        let timeout_min = super::super::tick::PROGRESS_TIMEOUT_S / 60;
        assert!(RETRY_AT_MIN.windows(2).all(|pair| pair[0] < pair[1]) && RETRY_AT_MIN.iter().all(|minute| *minute < timeout_min));
    }

    #[test]
    fn autopilot_ask_run_receipt_uses_the_completed_attempt() {
        let item = ask("k", "s", Role::Leader);
        let runs = [
            attempt(&item, 1, Phase::Ended, vec![not_sent()]),
            RunView { result: json!("late answer"), ..attempt(&item, 2, Phase::Completed, vec![]) },
        ];
        assert_eq!(
            receipt_for(&runs, "k").map(|receipt| receipt.body),
            Some("late answer".to_owned()),
        );
    }

    #[test]
    fn autopilot_ask_run_source_and_workflow_name_are_stable() {
        assert_eq!(ASK_WORKFLOW, "autopilot-ask");
        assert!(ASK_SOURCE.contains("ask(args.prompt, { session: args.session })"));
        assert!(ASK_SOURCE.starts_with("export default async function main(args: { prompt: string; session: string })"));
    }
}
