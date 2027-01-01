use super::*;

fn probe() -> String {
    include_str!("../../../workflows/hand-out.ts").replace(
        "export default async function main(",
        "async function mainOfTheHandOut(",
    ) + r#"
export default async function main() {
  const base = { deadlineMs: 1e13, delayMs: 3 * 60000, errors: 0, repairs: 0, base: "b" };
  const noChecks = { passed: 0, failed: [], pending: [] } as any;
  const queued = { passed: 0, failed: [], pending: ["ci"] } as any;
  const green = { passed: 2, failed: [], pending: [] } as any;
  const red = { passed: 0, failed: [{ name: "ci", detailsUrl: null }], pending: [] } as any;
  const pull = (state: any, conflict: any, checks: any): Seen =>
    ({ kind: "read" as const, pull: { url: "u", state, draft: false, branch: "b", mergeable: "MERGEABLE", conflict, base: "main", checks } });
  const first: any = advance({ ...base }, pull("OPEN", false, noChecks));
  const second: any = advance({ ...base, plain: 1 }, pull("OPEN", false, noChecks));
  const queuedAgain: any = advance({ ...base, plain: 1 }, pull("OPEN", false, queued));
  const last: any = advance({ ...base, last: true }, pull("OPEN", false, noChecks));
  const stillGreen: any = advance({ ...base }, pull("OPEN", false, green));
  const failedCheck: any = advance({ ...base }, pull("OPEN", false, red));
  const item = { topic: "t", id: "i", me: "herder-hands-r1", run_id: "r1" };
  const minute = 60000;
  return {
    first: [first.move, first.next?.plain, first.next?.delayMs],
    second: [second.move, second.outcome, second.result?.includes("no checks run on this PR")],
    queuedAgain: [queuedAgain.move, queuedAgain.next?.plain, queuedAgain.next?.delayMs],
    last: [last.move, last.outcome],
    stillGreen: [stillGreen.move, stillGreen.outcome, stillGreen.result?.includes("all checks green")],
    failedCheck: [failedCheck.move, failedCheck.note?.includes("ci")],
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

/// A repository without checks kept five items held for half a day (30.12.2026, telegramauto):
/// the follower now concludes green after a confirming read, and the sweep frees items whose
/// run ended without an answer. Waiting and interrupted runs wake or resume, so they stay.
#[test]
fn a_pr_without_checks_ends_soon_and_a_dead_run_frees_its_item() {
    let source = compile_workflow(&probe()).unwrap();
    let StepResult::Completed(value) = run_step(&source, &Journal::new(), &Value::Null) else {
        panic!("the probe did not complete");
    };
    let got = |key: &str| value[key].clone();
    assert_eq!(got("first"), json!(["sleep", 1, 180000]), "the first empty read waits once");
    assert_eq!(got("second"), json!(["finish", "done", true]), "the second empty read ends green");
    assert_eq!(got("queuedAgain"), json!(["sleep", null, 360000]), "queued checks reset the count and back off");
    assert_eq!(got("last"), json!(["finish", "done"]), "the deciding read ends green without checks");
    assert_eq!(got("stillGreen"), json!(["finish", "done", true]));
    assert_eq!(got("failedCheck"), json!(["repair", true]));
    assert_eq!(got("gone"), json!(true));
    assert_eq!(got("cancelled"), json!(true));
    assert_eq!(got("waiting"), Value::Null, "a waiting run wakes itself");
    assert_eq!(got("interrupted"), Value::Null, "an interrupted run resumes on the tick");
    assert_eq!(got("lostAnswer"), json!(true), "a completed run that still holds its item lost the answer");
    assert_eq!(got("settled"), Value::Null, "a fresh completion may still be settling");
    assert_eq!(got("foreign"), Value::Null);
}
