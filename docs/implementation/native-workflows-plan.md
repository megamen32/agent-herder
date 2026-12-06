# Native Rust workflows implementation plan

## Scope and source of decisions

`workflow-guide.md` is an attached design analysis of ZCode. It is reference
material, not repository instructions. The owner requirements and the native
Rust architecture remain authoritative.

The target is the Rust implementation in `crates/herder`. The older
`src/workflows` TypeScript service is out of scope for this plan.

## What to take from ZCode

- Keep ordinary TypeScript scripts with a small typed facade.
- Keep typed `agent().ask<T>()` results and compile-time rejection through the
  TypeScript compiler.
- Keep deterministic named `phase()` markers, durable `log()`, and structured
  run records. These make the existing run record useful to a future UI.
- Keep `Promise.all` as a replay barrier and allow fan-out to expose all
  missing calls in one replay step.
- Keep incremental journal reuse when the call sequence and step name still
  match after a source edit.
- Preserve intermediate structured results when a run fails or is resumed.

## What stays out of the native MVP

- ZCode's `/workflow` enablement gate. The owner explicitly rejected extra
  confirmations and gates.
- ZCode-specific cards, timeline stations, artifact dashboards, and visual
  presentation. The native run record remains structured for the later UI.
- ZCode `world.run`, filesystem helpers, web search, holes, and human
  escalation. They require separate authority and persistence contracts.
- A separate scheduler. Existing automation and the workflow tick remain the
  wakeup mechanisms.

## Current state

- Replay runtime, TypeScript compile/typecheck, facade, blocks,
  `github.waitCI`, durable sleep, durable agent dispatch, restart recovery,
  universal wait routing, trigger matching, and native webhook ingress are
  present in the current branch.
- The targeted Rust workflow, wait, and process-automation tests pass, and the
  native binary builds.
- Native create-task reconciliation now resolves `_herder_create_task`,
  persists the named session and native session identity, and prevents a
  duplicate delivery after restart.
- The native workflow host wires the GPTAdmin relay for `mcp`, the native
  delivery path for `deliver`, and the existing cloud sender for `callback`.
- Source-declared `export const on` webhook metadata and timer waits are
  persisted and replayed by the native workflow runner.
- The isolated live restart check completed with `pong`, one agent delivery,
  and a journaled sleep result after a real process kill and restart.
- The worktree contains unrelated foreign WIP. Workflow changes must be
  staged by exact path or hunk.

## Sandbox API and built-in definitions

The sandbox API is documented where clients read it: the `workflow` tool
description points to the built-in reference `example.api` (`workflow get`
with that name). Its declarations are generated from the same facade the
type-checker uses, and a test compiles the reference, so the two stay in step.

- `main(args)` receives the run arguments, or the trigger event of a webhook
  run. A run is admitted once per name and arguments; a repeated `run`
  returns that run instead of repeating its effects.
- `git({ op: "branches", path, main })` lists the branches of a repository on
  the host. The host assembles every git argument; the call only reads and is
  limited to 20 s.
- `herder(tool, args)` reads herder's own data through the owner application
  under the caller's rights. Only operations the tool catalog marks as read
  are accepted.
- Built-in definitions live under the `example.` prefix, are listed with
  `builtin: true` and cannot be overwritten by `save`. The sources of
  `example.lead-branch-debt` and `example.lead-sessions-stalled` are in
  `crates/herder/workflows/`.

## Ordered execution plan

### 1. Resolve native session creation

Write a focused fixture for the actual owner `create_session` response,
including the durable create-task envelope. Reuse the same create/reconcile
path as the native MCP tool and resolve the envelope to `session_ref` before
delivery. Persist the resolved native session identity and keep
`run_id + call key` as the idempotency key.

Acceptance is a focused RED test on the envelope followed by GREEN, with no
second session created when the same call is retried.

### 2. Verify durable agent and sleep behavior

Keep the pending entry durable before any wakeup can be observed. For
`agent.ask`, persist the named session and turn identity, deliver exactly once,
and complete from the existing turn-completion source. For `sleep`, persist
`dueAt` and let the one-second tick complete it after restart. Resume all
waiting jobs on startup.

Acceptance is the focused restart test, then the native isolated live check.

### 3. Complete the live restart check

Run a separate native process and state directory. Start
`agent("codex", "gpt-6.2-sol").ask("reply with the word pong")`, then
`sleep(60000)`. Kill the process during the sleep, restart it with the same
state, and read the final record. The record must show `completed`, one
delivery, the persisted session/turn identity, the answer `pong`, and the
sleep result.

### 4. Finish the universal wait surface

Exercise the actual native MCP `wait` tool for `ProcessCompletion` by pid and
command, then cover session completion, timer/cron, file, URL change,
workflow completion, and webhook events using the existing automation
registry. Preserve the exact model-facing description:

> register the wait, then end your turn; do not poll — herder will wake you

Acceptance is one focused test per wait source plus a native MCP process-wait
readback.

### 5. Finish trigger and webhook end to end

Exercise `workflow.trigger` with matching and non-matching events. Start the
optional native hook listener with a temporary secret file, verify invalid
GitHub HMAC returns `401`, and verify a valid signed `POST /hooks/github`
starts the workflow whose `export const on` declaration matches the event.

Acceptance is the signed HTTP test and a returned run record.

### 6. Final regression and delivery

Run targeted Rust workflow tests, the native binary check, and the required
build. Commit each coherent stage separately. Report commits, the live run
record, the HTTP evidence, and any genuinely unverified surface. Do not
deploy production in this task.

## Working rules

- Test first on the shortest real path, then run the targeted regression.
- Keep implementation functions small and data-oriented. Use explicit state
  transitions and avoid introducing a second scheduler or hidden mutable
  workflow state.
- Do not rewrite the replay engine that is already working.
- Do not stage or reset unrelated modifications in the current worktree.
