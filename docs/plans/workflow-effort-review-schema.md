# Workflow: effort per model, bounded review, structured outputs

Status: plan (2026-12-07). Implementation goes to Codex workers via herder workflow.
All code lives in `crates/herder/src/workflows.rs` (PRELUDE JS + engine) unless named.

## Today (facts from code, main d628817)

- `ask(prompt, {route})` in PRELUDE -> `__c("agent.ask", {harness, model, instance, cwd, prompt, timeout_ms})`.
- `dispatch_agent` creates a fresh session per call with `reasoning_effort: None`, then
  delivers the prompt with `settings: None`.
- The answer is the child's final assistant text. Engine: `serde_json::from_str(&answer).unwrap_or(Value::String(answer))`
  (local reader and `poll_remote` both). So: whole text is valid JSON -> object; anything else
  (prose, ```json fences, `VERDICT : OK`) -> plain string. No schema, no validation, no retry.
- Agent -> agent: no direct channel. The workflow script gets the value and pastes it into the next prompt.
- Saved workflows (`do-review-ci`, `code-review-ci`) decide with `indexOf("VERDICT: APPROVE")` /
  `includes("VERDICT: MERGE")`. A reply `VERDICT : OK` / `Verdict: approve` silently reads as REJECT
  (fail-closed, but a false reject: an extra fix round or a rejected branch, no error, no retry).
- `git` sandbox op supports only `branches`.

## 1. Reasoning effort: per-model default, per-step override

- Accepted values (Codex `model_reasoning_effort`): `none | minimal | low | medium | high | xhigh`.
  Alias `light -> low`. Unknown value: fail the step at dispatch with a clear error (not silently drop).
- PRELUDE: `ask(prompt, { effort, route: [{ model, effort, ... }] })`.
  Precedence: `step.effort > options.effort > EFFORT_DEFAULTS(model) > none (harness default)`.
- `EFFORT_DEFAULTS` (pure function on model id, matched by family substring):
  `terra -> high`, `sol -> medium`, `astra -> low`. Other models -> none.
- Engine: `dispatch_agent` passes `args["effort"]` into `Create::Named.reasoning_effort`
  (Codex already maps it to `config.model_reasoning_effort`) AND into `Deliver::Session.settings`
  (`TurnSettings { reasoning_effort }`) so a reused session also gets it.
  Non-Codex instances: pass it through; if the adapter cannot honour it, record
  `log({effort_ignored, instance})` once, never fail.
- Record the effective effort in `dispatch[key].effort` so `status` shows it.

## 2. Bounded review

- New read-only sandbox op `git({op:"diff", path, base, head, files?, max_bytes?})`:
  validates refs with `valid_reference`, files as repo-relative paths (no `..`, no options),
  returns `{files:[{path, status, additions, deletions}], diff, truncated, omitted:[path]}`; `max_bytes` default 120000.
- New PRELUDE helper `review({ path, base, head, files?, focus, acceptance, route?, schema? })`:
  1. `git diff` -> exact file list + diff text.
  2. Prompt states: review ONLY these files and hunks (listed), the diff is inline,
     you may open the listed files for context, do not review or explore other files,
     do not change anything. `focus`/`acceptance` go in verbatim.
  3. Calls `ask(..., { schema: schema ?? REVIEW_SCHEMA, route: route ?? [{model:"gpt-6.2-sol"}] })`.
  4. If `truncated`, split by files into several bounded asks and merge findings (pure merge fn).
- `REVIEW_SCHEMA`: `{ verdict: "approve"|"request_changes", findings: [{ file, line, severity: "blocker"|"major"|"minor", message, fix }] }`,
  `additionalProperties:false`, all required. A finding on a file outside the list is dropped and logged.

### 2a. Two review levels (owner decision 2026-12-07)

`review({..., mode})`, `mode: "bounded" | "full"`, default `"bounded"`.
- **bounded** (every feature/step, target ~2 min): diff hunks + small excerpts around them only;
  plus, when a changed hunk alters a function signature or exported name, the call sites of that
  name (`git grep -n`, max 30 lines) so a broken caller is still visible. Looks only for bugs in the
  changed code; no style/architecture. Default effort: model default (sol=medium).
- **full** (once after a batch of features is merged, before release): whole touched files,
  bug hunt plus architecture, style, test quality. Default route sol with effort high (owner: the reviewer must be the smart model; terra is not for reviews).
- The main quality gate is the integration test step of the workflow, not the review:
  `do-review-ci`/`code-review-ci` run tests first and only then the review; a red integration test
  ends the step without a review.

## 3. Structured outputs

- PRELUDE: `ask(prompt, { schema })` (JSON Schema object). Returns the validated object, never a string.
- Engine on dispatch with schema:
  - Codex: pass `outputSchema` on `turn/start` (app-server v2) through a new optional
    `output_schema: Option<Value>` on `TurnSettings` (or the Deliver request); the adapter forwards it.
  - Other harnesses: append to the prompt "Answer with ONLY one JSON object matching this schema: <schema>".
- On completion with schema (pure fn `parse_structured(text, schema) -> Result<Value, Vec<String>>`):
  strip one surrounding ```json fence, take the outermost `{...}`, `serde_json` parse,
  validate with the existing `jsonschema` crate (already a dependency).
- Mismatch: deliver a correction into the SAME session: "Your answer did not match the schema: <errors>. Reply with only the corrected JSON." Up to 2 corrections (`schemaRetries`, default 2), tracked in `dispatch[key].schema_attempts`.
  Still invalid -> the ask attempt fails with `schema_mismatch: <errors>` so `route` falls back.
- No schema -> behaviour unchanged (backward compatible).
- Update `example.api` reference and `do-review-ci` / `code-review-ci` to use `review()` + `schema`
  instead of `indexOf("VERDICT: ...")`.

## Acceptance

- Unit tests (pure): effort precedence and defaults table incl. `light->low` and unknown value error;
  `parse_structured` on: clean JSON, fenced JSON, prose with JSON inside, `VERDICT : OK` (error), schema violation (error list);
  `git diff` op refuses bad refs/paths and truncates with `omitted`.
- Engine test with a fake child: schema'd ask gets an invalid answer, receives one correction, returns the valid object;
  three invalid answers fail with `schema_mismatch` and fall to the next route step.
- Dispatch test: `Create.reasoning_effort` and deliver settings carry `high` for `gpt-6.1-terra` without explicit effort, and `low` when the step sets `effort:"light"`.
- Gate: cargo check --bins, clippy -D warnings, cargo test --lib (per AGENTS.md).

## 4. Observability and messages into a running workflow (next run, after 1-3 merge)

Today: `workflow status(run_id)` returns the whole job record: state, `metadata.events`
(every `phase()`/`log()`), `dispatch[key]` with the child `session_ref` (`wf_<run>_<key>`),
plus the source twice and every pending prompt in full (~20 KB). No inbox: `trigger` only
starts new runs, sandbox `wait` supports only `{kind:"timer"}`. The child is an ordinary
herder session, so it can be read (session/watch) and delivered to by hand, but nothing
documents that, and a message after the ask resolved is not seen by the script.

- `status` default `view:"compact"`: `{state, phase, started_at, elapsed_ms, current: [{key, model, effort, instance, session_ref, dispatched_at, attempts}], last_events: last 10, error}`. `view:"full"` keeps today's record.
- `workflow message {run_id, text, key?}`: appended to `result.inbox` (durable, idempotent by `input_id`).
  Without `key`: the script reads it with `await inbox()` (returns and drains messages) or
  `await wait({kind:"message", timeoutMs})`. With `key`: delivered as a steer into that running
  child session (mode steer, request_key `<run>:<key>:msg:<input_id>`); refused if the ask already resolved.
- Every child session gets title `wf <workflow>/<phase> <model>` so it is findable in session lists.
- Tests: compact status shape; message to inbox wakes a `wait({kind:"message"})`; steer to a resolved key is refused.

## 5. Retry continues the same session (owner bug report 2026-12-07)

Observed in do-review-ci run job-6a9ceaa5...: build route sol retries 3 -> four separate Codex
threads (01a24f76, 01a24fad, 01a24fc5, 01a24ffd). Attempts 1 and 3 hit the 1 h `timeoutMs` while
still working; the next attempt started a fresh thread from zero in the same worktree, while the old
thread may still be running there. Cause: `dispatch_agent` names a session per journal key
(`wf_<run>_<key>`) and every PRELUDE retry is a new `__c` call, so a new key and a new session.

- A retry on the same route step (same instance, harness, model) continues the previous session:
  PRELUDE passes `continue_key` = key of the previous attempt; the engine reuses its `session_ref`
  and delivers a continuation: "The previous turn ended with: <error>. Continue the same task from
  where you stopped; do not restart; check git status first." The original prompt is not re-sent.
- A new session only when the route step changes model/instance/harness, or the old session is
  unrecoverable (thread not found / archived / create failed). Then: interrupt the old session first
  (never two workers on one worktree) and put a handoff into the new prompt: original prompt + the old
  session's last assistant message (max 4 KB) + "the previous worker may have left commits; check git log".
- `timeoutMs` becomes an idle timeout: time since the child's last activity (turn item / message),
  not since dispatch. Add `maxMs` for a hard cap. A busy child is never declared failed by idle rules.
  On idle timeout: steer the same session "report status and continue", once, before failing the attempt.
- `dispatch[key]` records `continued_from` so `status` shows one session across attempts.
- Tests: retry after `Codex turn reported an error` reuses session_ref and sends the continuation,
  not the prompt; route step with another model creates a new session and interrupts the old one;
  a child with recent activity past `timeoutMs` is not failed; `maxMs` still fails it.

### 5a. Error classes and retry policy (owner, 2026-12-07)

Pure fn `classify(error) -> transient | quota | permanent`:
- transient: 429 rate limit, 500/502/503/504, overloaded / at capacity, network reset, timeout of a
  transport call, `Codex turn reported an error` without a quota marker. Default: retry FOREVER in the
  same session (continuation, see 5), exponential backoff with full jitter, base 10 s, cap 5 min.
  `status` shows `{retrying: class, attempt, next_at, last_error}`.
- quota: usage limit / quota exhausted / plan window used up. Switch to the next route step only if
  one is declared; otherwise wait until the reset time when the error gives it, else back off at the cap.
- permanent: invalid_request, empty prompt, auth refused, model not found, schema of the request
  invalid. Fail the attempt at once, no retries (today an empty prompt burned 6 retries in 100 s).
- `retries` in a route step becomes an optional cap for transient errors (default: unlimited).

### 5b. Concurrency per model

- Herder semaphore per (instance, model), default 8 slots, configurable. Slots = active workflow
  child turns herder knows of. Codex subagents are invisible, so AIMD: on 429 halve the model's
  limit (min 1), on each success +1 up to the configured max. A waiting ask shows `queued_for_slot`.

### 5c. ask() must return the turn's final answer

Reported: ask() resolved with an intermediate assistant message, so review ran extra rounds.
The completion reader must resolve only on turn completion (turn/completed) and take the final
answer of that turn (the last agent message after the last tool call), never an earlier commentary
message. Test: a turn with commentary, tool call, final message resolves with the final message.
