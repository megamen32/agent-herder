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
    gone: deadRunNote(item, { state: "failed", error: "boom" }, 0)?.includes("ended failed: boom"),
    cancelled: deadRunNote(item, { state: "cancelled" }, 0)?.includes("ended cancelled"),
    waiting: deadRunNote(item, { state: "waiting", updated_at_ms: minute }, 32 * minute),
    interrupted: deadRunNote(item, { state: "interrupted", updated_at_ms: minute }, 32 * minute),
    lostAnswer: deadRunNote(item, { state: "completed", updated_at_ms: minute }, 32 * minute)?.includes("ended without an answer for this item"),
    settled: deadRunNote(item, { state: "completed", updated_at_ms: minute }, 20 * minute),
    foreign: deadRunNote({ ...item, me: "herder-hands-r2" }, { state: "failed" }, 0),
  };
}
"#
}

/// A finished run that still holds its item did not settle it. Waiting and
/// interrupted runs can still resume, so the sweep leaves them alone.
#[test]
fn a_dead_run_frees_its_item() {
    let source = compile_workflow(&probe()).unwrap();
    let StepResult::Completed(value) = run_step(&source, &Journal::new(), &Value::Null) else {
        panic!("the probe did not complete");
    };
    let got = |key: &str| value[key].clone();
    assert_eq!(got("gone"), json!(true));
    assert_eq!(got("cancelled"), json!(true));
    assert_eq!(got("waiting"), Value::Null, "a waiting run wakes itself");
    assert_eq!(got("interrupted"), Value::Null, "an interrupted run resumes on the tick");
    assert_eq!(got("lostAnswer"), json!(true), "a completed run that still holds its item lost the answer");
    assert_eq!(got("settled"), Value::Null, "a fresh completion may still be settling");
    assert_eq!(got("foreign"), Value::Null);
}
