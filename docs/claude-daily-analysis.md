# Claude daily analysis workflow

`deploy/workflows/claude-daily-analysis.ts` is a daily analysis recipe, not an
armed schedule. It requires a Claude lead session to run it; the recipe delegates
a bounded, non-mutating check to GPT, then asks Claude to assess the worker's
evidence. Both the raw GPT result and Claude assessment are returned and logged.
Worker or assessor errors are included in the report rather than silently
reported as success.

## Activation and proof

1. Save the source with the existing `workflow_save` mechanism under
   `claude-daily-analysis`, `keep_days: 0`.
2. Run it from Claude with `focus` and the evidence/context available to the
   lead. The report's returned `complete` field and both result sections are
   the per-run record; a run error is not a successful daily report.
3. Arm a single daily wake for the Claude lead using the exact-session
   `wait_register` / workflow cadence mechanism described in
   [cadence-scheduler.md](cadence-scheduler.md). Keep this recipe as the only
   owner for that wake; do not create a second scheduler or legacy writer.
4. Verify one completed run per UTC day by inspecting the workflow result and
   logs, including a GPT task, Claude assessment, and any errors/unknowns.

This source change alone does not save or arm the workflow in a live Herder.
Until the activation steps are completed and a daily report is observed, W144
is not fulfilled.
