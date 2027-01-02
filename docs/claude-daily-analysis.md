# Claude daily analysis workflow

The existing recipe at deploy/workflows/claude-daily-analysis.ts has a UTC
06:00 cron trigger. The scheduler uses its usual durable occurrence admission
receipt; there is no second daily timer or replay mechanism. Manual runs may
supply a focus and evidence instead of the scheduled invocation's default.

The TypeScript recipe is a thin effects adapter for state reads, model asks and
report logging. Focus and route validation, prompt construction, section checks,
error classification and report formatting live in the deterministic Rust
helpers in `crates/herder/src/workflows/daily_analysis.rs`; each helper is
versioned and recomputed from journaled workflow inputs on replay.

The recipe delegates one bounded, read-only diagnostic task to GPT and asks
Claude to assess the retained evidence. Each role uses an explicit configured
instance and model; a harness label alone does not choose an executor. The
worker and assessment are requested without owner questions and have 15- and
10-minute wall-clock limits respectively. The report retains both results and
an explicit list of faults. Complete means both required report sections were
present, not that every claim in the model's answer was independently verified.
A worker or assessor error, malformed answer, unavailable configuration, or
report log failure cannot be reported as a complete run. Raw exceptions are
not included in the report.

## Activation and proof

1. Before arming the workflow, use the normal instance and model catalog to
   verify the intended GPT worker and Claude assessor. Record both exact
   instance/model pairs in this workflow's existing durable state, under the
   config key. For example, with placeholders (not real account settings):

       {"worker":{"instance":"GPT_INSTANCE","model":"GPT_MODEL"},
        "assessor":{"instance":"CLAUDE_INSTANCE","model":"CLAUDE_MODEL"}}

   The role routes must be distinct pairs. Do not copy secrets into state.
   If either route is unavailable, leave the schedule inactive; the recipe
   will return an incomplete configuration report without starting a model.
2. Save the source using workflow_save under claude-daily-analysis,
   keep_days: 0. Use the existing automation controls to enable the single
   UTC 06:00 cron trigger only when the verified configuration is ready.
3. Verify one completed scheduled run by its occurrence receipt and report:
   one GPT task, Claude assessment, and honest errors/unknowns. Neither a
   saved recipe nor an enabled trigger proves that the daily report was
   delivered. The source change alone does not activate or run any schedule.
