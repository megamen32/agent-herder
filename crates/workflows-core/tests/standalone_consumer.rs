//! A host that depends on `workflows-core` alone (no herder, no QuickJS) drives a
//! workflow through the journal-replay protocol. The "guest" is a plain closure
//! that asks the reducer for each effect, exactly as the VM adapter does.

use serde_json::{Value, json};
use workflows_core::journal::{Journal, JournalValue, journal_revision, sequence_journal, stamp_journal};
use workflows_core::model::{PendingCall, StepResult};
use workflows_core::reducer::{Call, ReplayState, finish};
use workflows_core::resume::resume_journal;

/// Program: `a = ask("one"); b = ask("two", a); return [a, b]`.
fn ask(state: &mut ReplayState, key: &str, args: Value) -> Value {
    match state.call(key.into(), "ask".into(), args) {
        Call::Answer(value) => value,
        Call::ReadReceipt(_) => unreachable!("plain answers need no receipt"),
    }
}

fn program(state: &mut ReplayState) -> Result<(Option<String>, Option<Value>), String> {
    let first = ask(state, "1:ask", json!("one"));
    if first["done"] != true {
        return Ok((None, None));
    }
    let second = ask(state, "2:ask", json!(["two", first["value"]]));
    if second["done"] != true {
        return Ok((None, None));
    }
    Ok((None, Some(json!([first["value"], second["value"]]))))
}

fn replay(journal: &Journal) -> StepResult {
    let mut state = ReplayState::new(journal.clone());
    let outcome = program(&mut state);
    finish(outcome, state.into_pending())
}

fn answer(journal: &mut Journal, call: &PendingCall, value: Value) {
    stamp_journal(journal, call, JournalValue::Ok { ok: true, value, rev: 0, issued_rev: 0 });
}

#[test]
fn host_drives_a_workflow_to_completion_one_effect_at_a_time() {
    let mut journal = Journal::new();
    let mut suspended = 0;
    let result = loop {
        match replay(&journal) {
            StepResult::Suspended(calls) => {
                suspended += 1;
                assert_eq!(calls.len(), 1, "one effect per step");
                let call = &calls[0];
                assert_eq!(call.issued_rev, journal_revision(&journal));
                answer(&mut journal, call, json!(format!("answer to {}", call.key)));
            }
            done => break done,
        }
    };
    assert_eq!(suspended, 2);
    assert_eq!(result, StepResult::Completed(json!(["answer to 1:ask", "answer to 2:ask"])));
}

#[test]
fn journal_survives_a_restart_and_orders_settlements() {
    let mut journal = Journal::new();
    let StepResult::Suspended(calls) = replay(&journal) else { panic!("first step suspends") };
    answer(&mut journal, &calls[0], json!("x"));
    sequence_journal(&mut journal);
    let saved = serde_json::to_string(&journal).unwrap();
    let restored: Journal = serde_json::from_str(&saved).unwrap();
    assert_eq!(restored, journal);
    assert_eq!(resume_journal(&restored, false, &[]), restored);
    let StepResult::Suspended(next) = replay(&restored) else { panic!("second step suspends") };
    assert_eq!(next[0].key, "2:ask");
}
