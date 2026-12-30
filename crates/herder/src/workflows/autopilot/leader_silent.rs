//! Pure: a chat whose leader does not answer goes on by itself. One leader reviews every chat of the accounts, so
//! an answer nobody sees (24.12.2026: 12 minutes) would stop them all.
use super::{
    ask_delivery::{Delivery, delivery_of},
    ask_run::{self, RunView},
    declared::claims_end,
    tick::{Effect, Receipt, Runtime},
};
use crate::adapters::chatgpt::autopilot_turn::Status;

/// Seconds the leader has for a review. Its answers take 10 to 45 seconds.
pub const SILENT_S: u64 = 240;
/// Results in a row that go on without a review. After them the run waits for the leader up to its time limit.
pub const MAX_UNREVIEWED: usize = 3;
/// What the executor is told in place of the leader's correction.
pub const GO_ON: &str = "Продолжай: выполни следующий незавершённый шаг задачи и покажи результат проверки. Если всё уже сделано, ничего не меняй и дай итог со ссылками и проверками.";

/// The verdict that stands in for the review nobody gave, or `None` while the leader has time. A result the executor
/// itself calls the end always waits: only the leader may accept it. A question that provably never reached the
/// leader waits too, since it is asked again (`ask_run::retry_due`).
pub fn receipt(runtime: &Runtime, runs: &[RunView], status: Status<'_>, now_ms: u64) -> Option<Receipt> {
    let run = runtime.run.as_ref()?;
    let asked = runtime.pending.iter().find(|intent| intent.receipt.is_none() && matches!(intent.effect, Effect::AskLeader { .. }))?;
    let refused = ask_run::latest_attempt(runs, &asked.key).is_some_and(|last| delivery_of(last.phase, &last.dispatches) == Delivery::NotSent);
    let gave_up = ask_run::latest_attempt(runs, &asked.key).is_some_and(|last| super::unknown_ask::gave_up(&last.result));
    let unreviewed = run.state.corrections.iter().rev().take_while(|sent| sent.text == GO_ON).count();
    let waits = refused
        || (!gave_up && (claims_end(run) || status == Status::Running
            || unreviewed >= MAX_UNREVIEWED
            || (now_ms / 1000).saturating_sub(run.state.last_progress_at) < SILENT_S))
        || (gave_up && (claims_end(run) || status == Status::Running || unreviewed >= MAX_UNREVIEWED));
    (!waits).then(|| Receipt { key: asked.key.clone(), body: verdict() })
}

fn verdict() -> String {
    serde_json::json!({"verdict": "continue", "next_prompt": GO_ON, "reason": null}).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::chatgpt::{autopilot_loop::Correction, autopilot_review::{Verdict, parse_verdict}};
    use crate::workflows::autopilot::{ask_queue::{Ask, Role}, ask_run::{ASK_WORKFLOW, Phase, ask_args}, production_edges::run_request_key, tick::{Intent, Run}};
    use serde_json::{Value, json};

    const ASKED_S: u64 = 100;
    const LATE_MS: u64 = (ASKED_S + SILENT_S) * 1000;

    fn runtime(sent: &[&str], declared: Option<&str>, effect: Option<Effect>) -> Runtime {
        let corrections: Vec<_> = sent.iter().map(|text| Correction { result_id: "old".into(), text: (*text).into(), confirmed: true }).collect();
        let mut run: Run = serde_json::from_value(json!({"cursor": "c", "expected_user": null, "human": [], "goal": "g", "result": "", "callback": null, "progress": null,
            "state": crate::adapters::chatgpt::autopilot_loop::State::new("run".into(), ASKED_S),
            "reservation": {"worker": "w", "summarizer": "s", "leader": "l"}})).unwrap();
        run.state.corrections = corrections;
        run.declared = declared.map(|state| json!({"state": state}));
        let pending = effect.into_iter().map(|effect| Intent { key: "ask".into(), effect, receipt: None, attempts: 0, handed: None }).collect();
        Runtime { run: Some(run), pending, ..Runtime::default() }
    }

    fn leader() -> Option<Effect> {
        Some(Effect::AskLeader { session: "l".into(), result_id: "r".into(), prompt: "p".into() })
    }

    fn attempt(phase: Phase, dispatches: Vec<Value>) -> Vec<RunView> {
        let ask = Ask { key: "ask".into(), session: "l".into(), role: Role::Leader, prompt: "p".into() };
        vec![RunView { kind: "workflow".into(), request_key: run_request_key(ASK_WORKFLOW, "ask"), phase, args: ask_args(&ask, 1), result: Value::Null, dispatches, updated_ms: 0 }]
    }

    #[test]
    fn autopilot_leader_silent_table() {
        let summarizer = Some(Effect::AskSummarizer { session: "s".into(), result_id: "r".into(), prompt: "p".into() });
        let refused = attempt(Phase::Ended, vec![json!({"dispatched": false, "refusal": {"code": "adapter_refused", "effect": "none"}})]);
        let open = attempt(Phase::Open, vec![]);
        let cases = [
            ("asked and silent", runtime(&[], None, leader()), open.clone(), Status::Ended, LATE_MS, true),
            ("waits behind another chat", runtime(&[], None, leader()), vec![], Status::Ended, LATE_MS, true),
            ("still has time", runtime(&[], None, leader()), open.clone(), Status::Ended, LATE_MS - 1000, false),
            ("never reached the leader", runtime(&[], None, leader()), refused, Status::Ended, LATE_MS, false),
            ("nothing asked", runtime(&[], None, None), vec![], Status::Ended, LATE_MS, false),
            ("the goal is not known yet", runtime(&[], None, summarizer), open.clone(), Status::Ended, LATE_MS, false),
            ("the executor says it is done", runtime(&[], Some("done"), leader()), open.clone(), Status::Ended, LATE_MS, false),
            ("the executor is at work", runtime(&[], Some("active"), leader()), open.clone(), Status::Ended, LATE_MS, true),
            ("the chat is writing", runtime(&[], None, leader()), open.clone(), Status::Running, LATE_MS, false),
            ("two unreviewed", runtime(&["fix", GO_ON, GO_ON], None, leader()), open.clone(), Status::Ended, LATE_MS, true),
            ("three unreviewed", runtime(&[GO_ON, GO_ON, GO_ON], None, leader()), open.clone(), Status::Ended, LATE_MS, false),
            ("a review in between", runtime(&[GO_ON, GO_ON, GO_ON, "fix"], None, leader()), open, Status::Ended, LATE_MS, true),
        ];
        for (name, runtime, runs, status, now_ms, goes_on) in cases {
            assert_eq!(receipt(&runtime, &runs, status, now_ms).is_some(), goes_on, "{name}");
        }
    }

    #[test]
    fn autopilot_leader_silent_body_is_a_verdict_of_the_leader() {
        assert_eq!(parse_verdict(&verdict()), Ok(Verdict::Continue(GO_ON.into())));
    }
}
