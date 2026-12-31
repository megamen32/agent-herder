# Claude daily analysis workflow

`deploy/workflows/claude-daily-analysis.ts` is a daily analysis recipe with a
UTC 06:00 cron trigger. The scheduled invocation uses its default focus; manual
runs may override it. The recipe delegates
a bounded, non-mutating check to GPT, then asks Claude to assess the worker's
evidence. Both the raw GPT result and Claude assessment are returned and logged.
Worker or assessor errors are included in the report rather than silently
reported as success.

## Activation and proof

1. Save the source with the existing `workflow_save` mechanism under
   `claude-daily-analysis`, `keep_days: 0`; its `export const on` registers a
   daily UTC 06:00 run with the cadence scheduler.
2. The cron invocation uses the default focus and available evidence/context;
   manual runs may supply `focus` and `evidence`. The returned `complete` field
   and both result sections are the per-run record; an error is not success.
3. Verify a completed scheduled run by inspecting the workflow result and logs,
   including a GPT task, Claude assessment, and any errors/unknowns. The source
   change still must be saved in the live Herder before the schedule is active.
