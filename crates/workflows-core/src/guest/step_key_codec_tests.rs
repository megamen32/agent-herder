//! Pure synthetic replay boundary. No effect host is invoked.
use super::*;
use crate::model::{PendingCall, StepResult};
use crate::journal::JournalValue;
use crate::step_key::StepKeyCodec;
use serde_json::json;

fn replay(source: &str, journal: &Journal, step_key_codec: StepKeyCodec) -> StepResult {
    run_replay(ReplayInput { source, journal, args: &Value::Null,
        stable_ask_keys: true, tool_owners: &[] }, ReplayControls { step_key_codec, ..Default::default() })
}

fn pending(result: StepResult) -> Vec<PendingCall> {
    match result { StepResult::Suspended(calls) => calls, other => panic!("expected pending: {other:?}") }
}

#[test]
fn encoded_name_is_one_segment_and_percent_literal_is_distinct() {
    let source = r#"async function main() { return Promise.all([
        step("a/b#c:é", async s => s.now()),
        step("a%2Fb%23c%3A%C3%A9", async s => s.now())
    ]); }"#;
    let calls = pending(replay(source, &Journal::new(), StepKeyCodec::PercentEncodedV1));
    let keys: Vec<_> = calls.iter().map(|call| call.key.as_str()).collect();
    assert_eq!(keys, ["step:a%2Fb%23c%3A%C3%A9#1@-/0:now",
        "step:a%252Fb%2523c%253A%25C3%25A9#1@-/0:now"]);
}

#[test]
fn flat_name_cannot_alias_a_nested_step_path() {
    let source = r#"async function main() { return Promise.all([
        step("outer#1@-/step:inner", async s => s.now()),
        step("outer", async s => s.step("inner", async t => t.now()))
    ]); }"#;
    let calls = pending(replay(source, &Journal::new(), StepKeyCodec::PercentEncodedV1));
    assert_eq!(calls.len(), 2);
    assert_ne!(calls[0].key, calls[1].key);
    assert_eq!(calls[0].key, "step:outer%231%40-%2Fstep%3Ainner#1@-/0:now");
    assert_eq!(calls[1].key, "step:outer#1@-/step:inner#1@-/0:now");
}

#[test]
fn legacy_journal_replays_original_raw_key_without_new_work() {
    let source = r#"async function main() { return step("a/b#c:é", async s => s.now()); }"#;
    let journal = Journal::from([("step:a/b#c:é#1@-".into(),
        JournalValue::Ok {ok:true,value:json!(7),rev:0,issued_rev:0})]);
    assert_eq!(replay(source, &journal, StepKeyCodec::Legacy), StepResult::Completed(json!(7)));
}

#[test]
fn encoded_journal_replays_exact_name_without_new_work() {
    let source = r#"async function main() { return step("a/b#c:é", async s => s.now()); }"#;
    let journal = Journal::from([("step:a%2Fb%23c%3A%C3%A9#1@-".into(),
        JournalValue::Ok {ok:true,value:json!(7),rev:0,issued_rev:0})]);
    assert_eq!(replay(source, &journal, StepKeyCodec::PercentEncodedV1), StepResult::Completed(json!(7)));
}

#[test]
fn partial_journal_keeps_the_original_effect_key_in_each_codec() {
    let source = r#"async function main() { return step("a/b#c:é", async s => s.now()); }"#;
    for (codec, prefix) in [
        (StepKeyCodec::Legacy, "step:a/b#c:é#1@-"),
        (StepKeyCodec::PercentEncodedV1, "step:a%2Fb%23c%3A%C3%A9#1@-"),
    ] {
        let first = pending(replay(source, &Journal::new(), codec));
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].key, format!("{prefix}/0:now"));
        let journal = Journal::from([(first[0].key.clone(),
            JournalValue::Ok {ok:true,value:json!(7),rev:1,issued_rev:0})]);
        let second = pending(replay(source, &journal, codec));
        assert_eq!(second.len(), 1);
        // Only the named-step completion remains; the prior effect is not issued again.
        assert_eq!(second[0].key, prefix);
        assert_eq!(second[0].kind, "step");
    }
}
