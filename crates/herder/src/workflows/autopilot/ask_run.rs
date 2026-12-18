//! Pure decisions for autopilot Enqueue steps: which standalone `agent.ask` run an ask maps to,
//! whether its session head may start, and how a finished run becomes a tick receipt.
//! The edge that admits and reads those runs is `production_ask.rs`.
use super::{
    ask_queue::{self, Ask, Queue, Role},
    executor,
    production_edges::run_request_key,
    tick::Receipt,
};
use crate::application::automation_jobs::JobState;
use serde_json::{Value, json};

/// Label of the admitted run; its request key is `{ASK_WORKFLOW}:manual:{digest(ask key)}`.
pub const ASK_WORKFLOW: &str = "autopilot-ask";
/// Guest body of the run: one `ask` with the workflow route defaults, answer as the run result.
pub const ASK_SOURCE: &str =
    "export default async function main(args) {\n  return await ask(args.prompt);\n}\n";
pub const BEHIND: &str = "ask waits behind the session head; not admitted";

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

/// Args of the admitted run. The ask key is also the manual key, so a retry returns the same run.
pub fn ask_args(ask: &Ask) -> Value {
    json!({
        "autopilot_ask": ask.key,
        "session": ask.session,
        "role": role_name(&ask.role),
        "prompt": ask.prompt,
    })
}

/// The ask a run was admitted for, if the run is an autopilot ask.
pub fn ask_of_run(run: &RunView) -> Option<Ask> {
    if run.kind != "workflow" {
        return None;
    }
    let key = run.args["autopilot_ask"].as_str().filter(|key| !key.is_empty())?;
    if run.request_key != run_request_key(ASK_WORKFLOW, key) {
        return None;
    }
    Some(Ask {
        key: key.to_owned(),
        session: run.args["session"].as_str()?.to_owned(),
        role: role_from_name(run.args["role"].as_str()?)?,
        prompt: run.args["prompt"].as_str()?.to_owned(),
    })
}

/// The open asks in admission order, as the per-session queue. A conflicting duplicate key is
/// skipped: the first admitted entry keeps its place.
pub fn open_queue(runs: &[RunView]) -> Queue {
    runs.iter()
        .filter(|run| run.phase == Phase::Open)
        .filter_map(ask_of_run)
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

/// The receipt for the ask `key`, once its run completed. Open and ended runs yield nothing.
pub fn receipt_for(runs: &[RunView], key: &str) -> Option<Receipt> {
    runs.iter()
        .find(|run| ask_of_run(run).is_some_and(|ask| ask.key == key))
        .filter(|run| run.phase == Phase::Completed)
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
            args: ask_args(ask),
            result,
        }
    }

    #[test]
    fn autopilot_ask_run_args_table() {
        let cases = [
            (ask("k1", "s", Role::Summarizer), "summarizer"),
            (ask("k2", "t", Role::Leader), "leader"),
        ];
        for (item, role) in cases {
            let args = ask_args(&item);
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

    #[test]
    fn autopilot_ask_run_source_and_workflow_name_are_stable() {
        assert_eq!(ASK_WORKFLOW, "autopilot-ask");
        assert!(ASK_SOURCE.contains("ask(args.prompt)"));
        assert!(ASK_SOURCE.starts_with("export default async function main(args)"));
    }
}
