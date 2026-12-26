//! Settlement order at the real boundary: a program replayed by QuickJS.
//! The recorded completion order, not key or call order, decides which
//! continuation runs first and therefore which key the next effect gets.

use super::*;
use crate::exec_receipt::{ExecError, PreparedExec, options_hash};
use crate::journal::{JournalValue, sequence_journal, stamp_journal};
use crate::model::{PendingCall, StepResult};
use crate::resume::native_resume_journal;
use serde_json::json;
use std::sync::Mutex;

fn replay_with(source: &str, journal: &Journal, native_loader: Option<ReplayLoader>) -> StepResult {
    let input = ReplayInput { source, journal, args: &Value::Null, key_scheme: super::KeyScheme::CURRENT, tool_owners: &[] };
    run_replay(input, ReplayControls { native_loader, ..Default::default() })
}
fn replay(source: &str, journal: &Journal) -> StepResult {
    replay_with(source, journal, None)
}
fn pending(step: StepResult) -> Vec<PendingCall> {
    match step {
        StepResult::Suspended(calls) => calls,
        other => panic!("expected a suspended step, got {other:?}"),
    }
}
fn ok(value: Value) -> JournalValue {
    JournalValue::Ok { ok: true, value, rev: 0, issued_rev: 0 }
}
fn err(error: &str) -> JournalValue {
    JournalValue::Err { ok: false, error: error.into(), rev: 0, issued_rev: 0 }
}
/// Commits one observation the way a host does: stamp, then fix its place in the order.
fn settle(journal: &mut Journal, calls: &[PendingCall], key: &str, value: JournalValue) {
    let call = calls.iter().find(|call| call.key == key).expect("the call is pending");
    stamp_journal(journal, call, value);
    sequence_journal(journal);
}
/// The effect issued by each branch, in the order the program reached it.
fn targets(calls: &[PendingCall]) -> Vec<(&str, &str)> {
    calls.iter().map(|call| (call.key.as_str(), call.args["target"].as_str().unwrap_or("-"))).collect()
}

const BRANCHES: &str = r#"async function main() {
    const branch = async name => {
        try { await mcp(name, "read", {}); } catch (_) { return mcp(name + "-failed", "next", {}); }
        return mcp(name + "-ok", "next", {});
    };
    return Promise.all([branch("a"), branch("b"), branch("c")]);
}"#;

#[test]
fn continuations_follow_the_recorded_order_for_every_permutation() {
    let first = pending(replay(BRANCHES, &Journal::new()));
    assert_eq!(targets(&first), [("0:mcp", "a"), ("1:mcp", "b"), ("2:mcp", "c")]);
    for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
        let mut journal = Journal::new();
        for index in order {
            settle(&mut journal, &first, &format!("{index}:mcp"), ok(json!(index)));
        }
        let next = pending(replay(BRANCHES, &journal));
        let expected: Vec<_> = order.iter().enumerate()
            .map(|(position, index)| (format!("{}:mcp", position + 3), format!("{}-ok", ["a", "b", "c"][*index])))
            .collect();
        let expected: Vec<_> = expected.iter().map(|(key, target)| (key.as_str(), target.as_str())).collect();
        assert_eq!(targets(&next), expected, "completion order {order:?}");
    }
}

#[test]
fn a_rejection_keeps_its_place_between_successes() {
    let first = pending(replay(BRANCHES, &Journal::new()));
    let mut journal = Journal::new();
    settle(&mut journal, &first, "2:mcp", ok(json!(1)));
    settle(&mut journal, &first, "0:mcp", err("boom"));
    settle(&mut journal, &first, "1:mcp", ok(json!(1)));
    assert_eq!(targets(&pending(replay(BRANCHES, &journal))), [("3:mcp", "c-ok"), ("4:mcp", "a-failed"), ("5:mcp", "b-ok")]);
}

#[test]
fn a_late_settlement_never_moves_keys_already_issued() {
    let first = pending(replay(BRANCHES, &Journal::new()));
    let mut journal = Journal::new();
    settle(&mut journal, &first, "1:mcp", ok(json!(1)));
    let before = pending(replay(BRANCHES, &journal));
    assert_eq!(targets(&before), [("0:mcp", "a"), ("2:mcp", "c"), ("3:mcp", "b-ok")]);
    // `0:mcp` sorts first by key but finished later: `b-ok` must keep `3:mcp`.
    settle(&mut journal, &first, "0:mcp", ok(json!(1)));
    let after = pending(replay(BRANCHES, &journal));
    assert_eq!(targets(&after), [("2:mcp", "c"), ("3:mcp", "b-ok"), ("4:mcp", "a-ok")]);
}

#[test]
fn a_restart_and_a_resume_replay_the_same_pending_calls() {
    let first = pending(replay(BRANCHES, &Journal::new()));
    let mut journal = Journal::new();
    for key in ["2:mcp", "0:mcp", "1:mcp"] {
        settle(&mut journal, &first, key, if key == "0:mcp" { err("boom") } else { ok(json!(1)) });
    }
    let live = pending(replay(BRANCHES, &journal));
    let restored: Journal = serde_json::from_str(&serde_json::to_string(&journal).unwrap()).unwrap();
    assert_eq!(pending(replay(BRANCHES, &restored)), live);
    let resumed = native_resume_journal(&restored, true, false, &[]).unwrap();
    assert_eq!(pending(replay(BRANCHES, &resumed)), live, "a native run resumes with every recorded decision");
}

#[test]
fn receipts_and_plain_answers_share_one_order() {
    const MIXED: &str = r#"async function main() {
        const run = async name => { const out = await exec({argv:[name]}); return mcp(name + ":" + out, "next", {}); };
        const read = async () => { await mcp("read", "read", {}); return mcp("read-ok", "next", {}); };
        return Promise.all([run("slow"), read(), run("fast")]);
    }"#;
    let first = pending(replay(MIXED, &Journal::new()));
    let receipt = |key: &str| {
        let args = &first.iter().find(|call| call.key == key).unwrap().args;
        let prepared = PreparedExec {
            execution_id: key.into(), options_hash: options_hash(args), principal: "p".into(), instance: "i".into(),
            run_id: "r".into(), step_key: key.into(), policy_generation: "g".into(), timeout_ms: 1,
        };
        JournalValue::Exec { native_exec: ExecJournal::completed(prepared), rev: 0, issued_rev: 0 }
    };
    let mut journal = Journal::new();
    settle(&mut journal, &first, "2:exec", receipt("2:exec"));
    settle(&mut journal, &first, "1:mcp", ok(json!(1)));
    settle(&mut journal, &first, "0:exec", receipt("0:exec"));
    let reads = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&reads);
    let loader: ReplayLoader = Arc::new(move |saved| {
        let id = saved.prepared.as_ref().unwrap().execution_id.clone();
        seen.lock().unwrap().push(id.clone());
        Ok(json!(id))
    });
    let next = pending(replay_with(MIXED, &journal, Some(loader)));
    assert_eq!(targets(&next), [("3:mcp", "fast:2:exec"), ("4:mcp", "read-ok"), ("5:mcp", "slow:0:exec")]);
    // Receipts are read in call order; only the settlement order drives the program.
    assert_eq!(*reads.lock().unwrap(), ["0:exec", "2:exec"]);
}

#[test]
fn an_unreadable_receipt_rejects_in_place_instead_of_reissuing_the_command() {
    const CAUGHT: &str = r#"async function main() {
        try { return await exec({argv:["x"]}); } catch (error) { return error.code; }
    }"#;
    let first = pending(replay(CAUGHT, &Journal::new()));
    let prepared = PreparedExec {
        execution_id: "e".into(), options_hash: options_hash(&first[0].args), principal: "p".into(), instance: "i".into(),
        run_id: "r".into(), step_key: "s".into(), policy_generation: "g".into(), timeout_ms: 1,
    };
    let mut journal = Journal::new();
    settle(&mut journal, &first, "0:exec", JournalValue::Exec { native_exec: ExecJournal::completed(prepared), rev: 0, issued_rev: 0 });
    let denied: ReplayLoader = Arc::new(|_| Err(ExecError::new("receipt_denied", "no")));
    for (loader, code) in [(None, "exec_reconcile_required"), (Some(denied), "receipt_denied")] {
        assert_eq!(replay_with(CAUGHT, &journal, loader), StepResult::Completed(json!(code)));
    }
}

/// Pure replay fixture: no external effects except the synthetic step settlement.
fn assert_step_replay_value(returned: &str, expected: &str, args: Value) {
    let source = format!(r#"async function main() {{
        const value = await step("fixture", () => {returned});
        return value === undefined ? "undefined" : value === null ? "null" : "other";
    }}"#);
    let first = pending(replay(&source, &Journal::new()));
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].kind, "step");
    assert_eq!(first[0].args, args);
    // The host settles step results as JSON. An absent value (undefined)
    // becomes null, and a fresh guest sees that same value on continuation.
    for ordered in [false, true] {
        let mut journal = Journal::new();
        let value = first[0].args.get("value").cloned().unwrap_or(Value::Null);
        stamp_journal(&mut journal, &first[0], ok(value));
        if ordered { sequence_journal(&mut journal); }
        assert_eq!(replay(&source, &journal), StepResult::Completed(json!(expected)));
        let persisted = serde_json::to_string(&journal).unwrap();
        let restored: Journal = serde_json::from_str(&persisted).unwrap();
        assert_eq!(replay(&source, &restored), StepResult::Completed(json!(expected)));
    }
}

#[test]
fn step_undefined_normalizes_to_json_null_live_and_restored() {
    assert_step_replay_value("undefined", "null", json!({}));
}

#[test]
fn step_explicit_null_stays_null_live_and_restored() {
    assert_step_replay_value("null", "null", json!({"value": null}));
}
