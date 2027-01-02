use super::*;

#[test]
fn blocked_repair_item_runs_in_the_date_free_workflow_sandbox() {
    let source = include_str!("../../../workflows/merge-green.ts").replace(
        "export default async function main(",
        "async function mergeGreenMain(",
    ) + r#"
export default async function main() {
  globalThis.Date = undefined;
  const pull = { repo: "owner/repo", number: 42, title: "t", labels: [], author: "owner", fork: false, draft: false,
    head: "head", branch: "b", base: "main", mergeable: "CONFLICTING", merge: "DIRTY", rollup: null,
    committedMs: 0, updatedMs: 0, checkedMs: 0, checks: [] };
  const item = { id: "pr-repo-42", state: "blocked", at: "2026-12-30T12:00:00.000Z" };
  return repairStep(pull, [item], {}, {}, 1798633800000);
}
"#;
    let source = compile_workflow(&source).unwrap();
    let StepResult::Completed(value) = run_step(&source, &Journal::new(), &Value::Null) else {
        panic!("the blocked-item path did not complete in the real workflow sandbox");
    };
    assert_eq!(value, "leave");
}

#[test]
fn merge_green_uses_the_native_withdrawal_reason() {
    let source = include_str!("../../../workflows/merge-green.ts").replace(
        "export default async function main(",
        "async function mergeGreenMain(",
    ) + r#"
export default async function main() {
  const pull = { repo: "owner/repo", number: 42, title: "Trial", labels: ["owner-hold"], author: "megamen32",
    fork: false, draft: false, head: "head", branch: "b", base: "main", mergeable: "CONFLICTING",
    merge: "DIRTY", rollup: null, committedMs: 0, updatedMs: 0, checkedMs: 0, checks: [] };
  return [
    pullWithdrawalReason(false, "Trial", []) === undefined,
    pullWithdrawalReason(true, "DO NOT MERGE", pull.labels),
    pullWithdrawalReason(false, "Trial", ["WIP"]),
    pullWithdrawalReason(false, pull.title, pull.labels),
    look(pull, [], [], 0),
  ];
}
"#;
    let source = compile_workflow(&source).unwrap();
    let StepResult::Completed(value) = run_step(&source, &Journal::new(), &Value::Null) else {
        panic!("pull withdrawal classification did not complete in the workflow sandbox");
    };
    assert_eq!(
        value,
        json!([
            true,
            "draft",
            "do not merge (title or label)",
            "hold (label)",
            "do not merge"
        ])
    );
}
