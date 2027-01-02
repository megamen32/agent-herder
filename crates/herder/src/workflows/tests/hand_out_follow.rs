use super::*;

fn probe() -> String {
    include_str!("../../../workflows/hand-out.ts").replace(
        "export default async function main(",
        "async function mainOfTheHandOut(",
    ) + r#"
export default async function main() {
  const item = { topic: "t", id: "i", me: "herder-hands-r1", run_id: "r1" };
  const minute = 60000;
  return {
    failed: deadRunNote(item, { state: "failed", error: "boom" }, 32 * minute),
    cancelled: deadRunNote(item, { state: "cancelled" }, 32 * minute),
    waiting: deadRunNote(item, { state: "waiting", updated_at_ms: minute }, 32 * minute) ?? null,
    interrupted: deadRunNote(item, { state: "interrupted", updated_at_ms: minute }, 32 * minute) ?? null,
    lostAnswer: deadRunNote(item, { state: "completed", updated_at_ms: minute }, 32 * minute),
    settled: deadRunNote(item, { state: "completed", updated_at_ms: minute }, 20 * minute) ?? null,
    foreign: deadRunNote({ ...item, me: "herder-hands-r2" }, { state: "failed" }, 32 * minute) ?? null,
  };
}
"#
}

#[test]
fn a_stale_completed_hand_out_releases_only_its_own_item() {
    let source = compile_workflow(&probe()).unwrap();
    let StepResult::Completed(value) = run_step(&source, &Journal::new(), &Value::Null) else {
        panic!("the probe did not complete");
    };
    assert_eq!(value["failed"], json!("Hand-out run r1 ended failed: boom"));
    assert_eq!(value["cancelled"], json!("Hand-out run r1 ended cancelled: no error recorded"));
    assert_eq!(value["waiting"], Value::Null, "a waiting run wakes itself");
    assert_eq!(value["interrupted"], Value::Null, "an interrupted run resumes on the tick");
    assert_eq!(
        value["lostAnswer"],
        json!("Hand-out run r1 ended completed: ended without an answer for this item"),
        "a completed run that still holds its item lost the answer",
    );
    assert_eq!(value["settled"], Value::Null, "a fresh completion may still be settling");
    assert_eq!(value["foreign"], Value::Null, "another holder's item stays untouched");
}
