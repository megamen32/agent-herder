# Workflow: isolation, engine defects, step(), resume, leader

Status: plan (2026-12-07). Owner-approved scope; implementation and review go to Codex workers
via herder workflow (impl terra=high, review sol, bounded to the diff). Builds on
`codex/workflow-effort-schema` (sections 1-3 of `workflow-effort-review-schema.md`), which merges first.
Sections 4 and 5-5c of that plan (compact status, inbox, same-session retries, idle `timeoutMs` +
`maxMs`, error classes, slots, final answer) belong to the effort/schema thread: do not touch
`dispatch_agent` retries or `ask_timeout` here beyond the hooks named below.

Owner rules: nothing mandatory (no default deadline, no default CPU limit). One workflow must never
slow another (isolation by default). AI reads `status`, not a GUI.

## Facts on main 4053323 (checked 2026-12-07)

- `herder_native_stdio` runs `#[tokio::main(flavor = "current_thread")]`.
- `advance()` calls `run_step()` (QuickJS, sync) directly on that runtime. A long sync loop in one
  workflow freezes every workflow, every MCP call and the tick of that owner.
- `tick()` (every 1 s) walks all runs sequentially and for each dispatched local ask calls
  `host.reader.completion()` synchronously: `read_snapshot_thread` takes the shared Codex control
  lock and sends `thread/read` with a 20 s timeout. Ten slow reads block the owner for minutes;
  creates, delivers and the model catalog wait on the same lock.
- `cancel()` only sets `Cancelled`; child sessions keep running (API notes say so).
- `wait` on `workflow_run` uses `JobState::terminal()`, which includes `Interrupted`; a workflow
  `Interrupted` is resumed by the next tick, so the waiter wakes on a run that is still going.
- `tick()` silently `continue`s a Waiting/Interrupted run with no `result` snapshot: stuck forever.
- Journal keys are positional `${seq}:${kind}`; every advance replays the whole script from the top.

## A. Isolation and engine defects (PR A, first)

A1. **Each run advances on its own thread.** `advance()` runs `run_step` via
`tokio::task::spawn_blocking` (or a small dedicated `std::thread` pool, sized by config, default =
CPU count), never on the owner runtime. `spawn_advance` already guarantees one advancing task per
run; keep that claim. QuickJS `Runtime` is already per step, so nothing is shared between runs.
Test: a workflow with `while(true){}` (with an opt-in CPU limit off) does not delay another run's
`log()` round trip or an MCP `workflow status` call; use a test-only hook to cancel the spinner.

A2. **Interrupt handler.** Install `Runtime::set_interrupt_handler` on every step runtime. It returns
true when (a) the run is `Cancelling`/`Cancelled` (shared `AtomicBool` per run, set by `cancel`), or
(b) an opt-in CPU budget is exceeded: `workflow run {..., limits: {cpuMs}}` or
`export const limits = { cpuMs }` in the source. Budget counts only the time spent inside
`run_step` (sync JS between awaits, summed per run in `result.cpu_ms`), never time waiting for
agents. Default: no budget. Exceeded -> run fails with `cpu_budget_exceeded: <ms>`.

A3. **Completion polling off the owner runtime.** Each dispatched local ask is polled by its own
spawned blocking task (at most one in flight per `run:key`, tracked like `inflight`), never inline
in `tick()`. `tick()` only schedules. A poll result is applied by compare-and-set on the job record:
the run is still `Waiting`, the key is still in `pending`, and `dispatch[key].native_session_id`
matches; otherwise the result is dropped and logged. This answers the review finding of 06.12
(late results overwriting the journal; cancelled runs continuing).

A4. **No shared Codex control lock for polling.** `CodexWorkflowReader::completion` must not use
`read_snapshot_thread` under the control lock. Use a separate read path (the existing
`CodexReader` / a dedicated app-server read connection) with a short per-read timeout (2 s,
"no answer yet" = `Ok(None)`, not an error). Worker: find the cheapest correct read path in
`adapters/codex` and state it in the PR.

A5. **Cancel stops children.** `cancel(run)` sets the run's abort flag (A2), then for every
`dispatch[key]` with a `session_ref` whose ask is not resolved, interrupts the child turn through the
host writer (`stop` with request key `wf-cancel:<run>:<key>`), records
`events += {kind:"cancel", key, session_ref, outcome}`. Failures are recorded, never retried
blind. Update `API_NOTES` (remove "does not stop a child session").

A6. **Waiter wakes only on real terminal states.** For `WorkflowRunCompletion` use
`Completed | Failed | Cancelled` only (not `Interrupted`). Same for `wait await kind=workflow_run`.

A7. **Run without snapshot fails with a reason** instead of being skipped forever:
`workflow_snapshot_missing` (from `65eeaf46`, `automation_jobs/mod.rs`).

Tests (unit/engine, fake reader): A1 isolation; A2 cancel interrupts a sync loop and CPU budget
fails a run; A3 a stale poll result after cancel or after the key resolved is dropped; A5 cancel
calls stop for the open child; A6 waiter does not fire on Interrupted.

## B. step(), resume (PR B)

### B1. API

```ts
const arch = await step("arch", async (s) => s.ask(archPrompt, { route }));
const dev  = await step("dev", { deps: { arch } }, async (s) => s.ask(devPrompt(arch), { route }));
while (!ok) {
  const review = await step("review", { deps: { dev, round } }, async (s) => s.ask(...));
}
```

- `step(name, fn)` or `step(name, { deps }, fn)`. `fn` receives `s`, a scoped facade with the same
  calls as the global one (`ask, agent, mcp, deliver, callback, sleep, wait, git, herder, log,
  phase, now, step`).
- Step key: `step:<name>#<occurrence>@<depsHash>`. `occurrence` = how many times `step(name)` was
  called before in this execution (1-based), so loop iterations get `review#1`, `review#2`.
  `depsHash` = sha-256 (first 16 hex) of a canonical JSON of `deps` (sorted keys); no deps -> `-`.
- Calls inside the step body via `s.*` get keys `<stepKey>/<n>:<kind>` with a counter local to the
  step. Changed deps -> new hash -> new key -> the step and every call inside it re-run; nothing has
  to be invalidated.
- When the body returns, the engine journals `<stepKey>` = `{ok:true, value}`. Next replay:
  `step()` finds the key and returns the value without calling `fn`.
- A step that throws journals nothing for `<stepKey>` (its inner Err entries stay); the error
  propagates as today.
- Global (positional) calls keep working as today. Rule: inside a step body only `s.*` calls are
  allowed. `workflow save` enforces it in the TypeScript driver: a facade call by bare name inside
  a function passed to `step` is a type-check error with a fix hint ("use s.ask").
- `ask()`'s route/retry loop in PRELUDE is a function of the facade, so `s.ask` = the same helper
  bound to the step's `__c`. Implement the facade as `makeFacade(callFn)` once and build both the
  global one and each `s` from it.
- Status: `dispatch[key]` and events show the step path, e.g. `review#2 / 0:agent.ask`.

### B2. Resume

`workflow resume { run_id, source?: "same" | "latest", rerun?: [stepName] }` on a `Failed` or
`Cancelled` run (also `Completed` with `rerun`):
- Same run id, state -> Waiting, `metadata.events += {kind:"resume", from_state, kept, dropped}`.
- Journal rebuild (pure fn `resume_journal(journal, source_changed, rerun) -> Journal`):
  - keep every `step:*` entry that is `ok` and its `ok` inner entries;
  - drop every `Err` entry, and every entry that was ISSUED after some dropped `Err` was
    journaled (its code may have branched on the error). Concurrent siblings issued before the
    error (`Promise.all([a, b, c])` where b failed) keep their `Ok` values: already-paid agents
    are never re-run. Needs one new fact per entry: the engine keeps a journal revision counter;
    each journal entry stores `rev` (when it was written) and each call stores `issued_rev` (the
    revision when it first appeared in `pending`). Drop rule: `entry.issued_rev >= err.rev`.
    Old runs without revisions fall back to "drop the first Err and every higher positional key".
    Caveat (document in example.api): replay requires the same call order, so a sibling that is
    re-run must be called at the same position; it is, because the script is unchanged;
  - `source: "latest"` (definition changed since the run started): keep only completed
    `step:*` entries and their inner entries; drop all top-level positional entries;
  - `rerun: ["review"]`: drop every `step:review#*` entry and its inner entries.
- The run reuses `dispatch` records of kept keys; dropped keys whose child session still runs are
  stopped first (A5 helper).
- Unit tests for `resume_journal` (pure): Promise.all of three asks where the middle one failed
  (the two others are kept, only the middle one re-dispatches), failure in the middle, failure in retry/fallback,
  failure inside a step body, source changed, rerun by name, loop occurrences.
- Engine test: run with steps a, b(deps a), c fails at c; resume -> a and b are not re-dispatched,
  c is; resume with `rerun:["b"]` -> b and c re-run; changed deps of b -> b re-runs.

## C. Leader: questions between sessions (PR C)

Finding (live probe 2026-12-07, codex-local, session `probe-human-request-20261207`, astra low):
- The Codex child lists three ways to ask: native `request_user_input`, native
  `request_user_input_async`, and herder `human_request` (herder MCP is present in children).
- Asked to ask a question that REQUIRES an answer, it chose `request_user_input_async`. herder saw it
  only as an assistant message ("Which color...? - Red - Blue"); the turn COMPLETED at once with
  `ANSWER=none`. Nobody was notified (`human_messages`: "operation is not connected").
  A workflow `ask()` would have resolved with that text as the step's answer.
- Delivering the answer as a new turn into the same session works: the child continued with it
  (`GOT_ANSWER=Blue; HOW=this new message`).
- `human_request create` never blocks either: it stores the request and returns; the answer comes
  later as a new turn ("Human request X has been answered... read it with human_request get").
Conclusion: there is no question that blocks until answered. The working primitive is
"turn ends with a question, answer arrives as the next turn in the same session"; the engine has to
recognise the question and keep the ask pending.

### C1. Protocol (harness-independent)

- `ask(prompt, { questions: true })` (default true when the run has a leader) appends to the
  prompt: "If you cannot continue without a decision, end your turn with ONLY this JSON:
  {\"question\": \"...\", \"options\": [...]?}. You will get the answer in this session and continue."
- Engine, on a completed child turn: if the final answer parses as `{question}` (pure fn
  `parse_question(text) -> Option<Question>`; ignore it when the ask has a schema that the answer
  matches), the ask stays pending: `dispatch[key].question = {id, text, options, asked_at}` and the
  run state shows `waiting_for: "leader"`.
- The question goes to the leader (C2). The answer is delivered into the SAME child session
  (request key `wf-answer:<run>:<key>:<qid>`): "Answer from the workflow leader: ... Continue the
  task." The ask keeps waiting for the next terminal turn. Max questions per ask: unlimited, but
  each is an event in `status`.
- A native Codex `request_user_input` / `request_user_input_async` item in the turn is a question
  too: the Codex completion reader reports it (item type + question + options) instead of a final
  answer. Worker: find the item type in the app-server stream / rollout and map it.
- If the child calls herder `human_request create` on its own session, the engine
  treats it the same way (hook: a human request whose `session_ref` is a workflow child of a run
  with a leader is routed to the leader; resolved with the leader's answer). Second priority.

### C2. Leader

- Declared per run: `workflow run {..., leader: {session_ref}}` (an existing session, for example
  the coordinator's lead) or `{instance, model, cwd, prompt}` (the engine creates
  `wf_<run>_leader` once and keeps it for the run), or in source `export const leader = {...}`.
- The engine delivers each question to the leader as a turn: run, workflow, step path, child
  session_ref, the question, the child's last 2 KB of context, and the instruction: "Answer with
  ONLY JSON {\"answer\": \"...\"} or {\"escalate\": \"question for the human\"}." Parsed with
  the schema machinery from section 3 of the effort plan.
- Questions to one leader are serialized (FIFO per leader); the leader session is reused.
- `escalate` or no leader: the question goes to the human: `status` shows
  `{waiting_for:"human", question_id, text}`, the run's `callback` parent (if any) gets one
  message, and `workflow answer {run_id, question_id, text}` resolves it (same delivery into the
  child). The leader's escalation answer is also delivered back to the leader as context.
- Tests: fake child answers `{"question":"red or blue?"}`, fake leader answers `{"answer":"blue"}`
  -> child gets the answer in the same session and its next final answer resolves the ask;
  escalate -> `workflow answer` resolves; no leader -> human path; two questions to one leader are
  serialized.

## D. Opt-in deadlines

- Per call: `maxMs` from section 5 of the effort plan (hard cap, opt-in). Not duplicated here.
- Per run: `workflow run {..., limits: {deadlineMs}}`: when exceeded the run is cancelled (A5)
  with error `run_deadline_exceeded`. Default none.
- CPU: A2. Default none.

## E. Parity with the zcode demo workflow (owner 2026-12-07)

Reference: the zcode demo (condensed in project files `plans/zcode-demo-workflow-summary.md`);
herder workflows were originally copied from zcode. What herder has and what is missing:

| zcode demo | herder today (main + effort branch) | Action |
| --- | --- | --- |
| `ask<T>(prompt)`, T = TS interface, JSDoc per field = schema | `ask(prompt, {schema})` with a hand-written JSON Schema (effort branch, section 3) | E1 |
| `agent(name, persona)` reused across rounds, same session keeps context | `agent(harness, model).ask` = new session per call; section 5 continues a session only for retries | E2 |
| `future(async () => ...)`, `Promise.all` | works already: un-awaited promises resolve on replay | example only |
| `phase()`, `log()` | yes (`metadata.events`) | none |
| `report(obj)` structured intermediate result | missing | E3 |
| `world.run(cmd, args, {timeoutMs, output:{tail}})` -> `{exitCode, stdout, stderr}` | missing (only `mcp()` 30 s/64 KiB and read-only `git`) | E4 |
| `artifact.markdown(id, md, {title, primary})` | missing | E5 |
| researchers in `Promise.all`; one failure loses paid siblings | sibling results are journaled, but a failed run cannot be resumed | B2 (resume keeps siblings) |
| confirmer agent per finding, then fixer, tests, fix loop | expressible | E6 example |

E1. **`ask<T>()` from a TS type.** At `workflow save` the TypeScript driver already type-checks the
source. Extend it: for every call `ask<T>(...)` / `s.ask<T>(...)` / `agentX.ask<T>(...)` with an
explicit type argument, generate a JSON Schema of `T` with the checker (object, string, number,
boolean, arrays, string-literal unions -> enum, optional -> not required, JSDoc of a property ->
`description`, `additionalProperties:false`), and rewrite the emitted call to pass
`{ schema: <generated> }` merged into its options (explicit `schema` wins). Unsupported types
(generics, functions, index signatures) -> save error naming the field. Pure function in the driver;
the engine sees an ordinary `schema` option. Tests: interface with JSDoc, enum union, optional,
nested array of objects -> expected schema; unsupported type -> clear error.

E2. **Named agents.** `const planner = agent("planner", { persona, route, effort })`;
`planner.ask(...)` reuses one child session per (run, name): the first ask creates
`wf_<run>_agent_<name>` with the persona as the first part of the first prompt; later asks deliver
into the same session. Old `agent(harness, model)` signature keeps working (detected by the second
argument being a string). `dispatch[key].agent = name`. Coordinate with section 5 (same reuse path
as same-session retries). Tests: two asks of one named agent hit one session_ref; two names -> two
sessions; resume keeps the agent's session.

E3. **`report(value)`.** Journaled like `log`, event kind `report`; compact `status` shows the last
report per run (`last_report`), full view lists all.

E4. **`run(cmd, args, opts)` (world.run).** Executes a process on the herder host through the
existing durable process executor (`wait kind=process mode=start` machinery: stable request key
`wf-run:<run>:<key>`, survives restarts, never re-started blind after an unknown outcome).
`opts: { cwd (required), env?, timeoutMs? (opt-in, default none), output?: { tail?: bytes (default
16 KiB), head? } }`. Returns `{ exitCode, stdout, stderr, truncated }`; a non-zero exit is a value,
not a throw. It is asynchronous like `ask` (the run waits in `Waiting`, the tick never blocks on it).
Allowed `cwd` roots come from owner config (`workflow.run_roots`, default: the instance's workspace
roots); outside -> error. Tests: echo, non-zero exit, tail truncation, restart while running
resumes waiting instead of re-running.

E5. **`artifact(id, content, { title, description?, kind: "markdown" | "json", primary? })`.**
Stored in `result.artifacts[id]` (size guard: big content goes to a file under the run directory,
status carries a path); `workflow status` lists `{id, title, bytes, primary}`; `workflow artifact
{run_id, id}` returns the content. Publishing elsewhere stays the script's job via `mcp()`.

E6. **Built-in example `example.review-confirm-fix`** (herder API, short): parallel reviewers with
two lenses via `step`, a confirmer `step` per finding (`deps: {finding}`), fixer as a named agent,
tests via `run`, failing tail fed back to the same fixer (max 2 rounds), independent fix review,
final `report` + `artifact`. It is also the acceptance test of A-E on a dev instance.

E7. **Readable child session titles, always (owner 2026-12-07).** Today `dispatch_agent` names every
child `wf_<job-id>_<key>` (`workflows.rs` ~1558, also ~2033) and Codex shows that as the thread
title: the sidebar is a wall of `wf_job-<hash>`. The author must not have to ask for names.
- Pure fn `child_title(workflow, ctx) -> String`, ctx = {agent name (E2), step path (B1, e.g.
  `review#2`), phase (last `phase()`), route model, prompt}. Format:
  `<workflow> · <agent or step or phase> [· #N]`, e.g. `do-review-ci · reviewer · #2`,
  `grepmesh-redaction · dev`. Fallback when there is no agent/step/phase: the first line of the
  prompt, words only, cut at a word boundary. Never a job id or hash. Max 60 chars; the workflow
  name is shortened first so the meaningful tail fits a sidebar.
- `#N` = occurrence of that agent/step in the run (B1 counter); retries in the same session keep
  the title; a new session for a fallback model adds ` · <model family>`.
- The title is sent as the create `name` (Codex `thread/name/set`, OpenCode/zcode title field).
  Worker: check whether `Create::Named` uses `name` as an idempotency/dedup key; if so, keep the
  old `wf_<run>_<key>` as the request key and pass the title separately. Run id and key stay
  visible in `dispatch[key]` and herder `sessions` metadata, not in the title.
- When the step/agent is known only after dispatch (phase changes), do not rename.
- Tests: titles for agent, step in a loop, phase only, prompt fallback, long workflow name cut,
  no `job-` substring ever.
- Goes in PR A (small, no dependency on step/agents: uses phase + prompt fallback now; agent/step
  names light up when B1/E2 land).

Order: E3 and E5 are small and go with PR B; E1, E2, E4 form PR D after C (E2 after section 5 of
the effort plan lands).

## Order and gates

1. Wait for `codex/workflow-effort-schema` to merge. Branch from main.
2. PR A (isolation + defects). Bounded sol review on the diff; integration test: two runs on a dev
   instance on server-44, one spinning, the other completes; cancel a run with a live child and
   see the child turn stop.
3. PR B (step + resume) on top of A. Live check: a 3-step workflow killed at step 3, resumed.
4. PR C (leader). Live check: child question answered by a leader session on server-44.
5. PR D (E1, E2, E4, E6). Live check: run example.review-confirm-fix on a small repo.
6. Full sol review of A-D, then deploy (dev-release.py, server-100), update `example.api`.

Gate for every PR: `cargo check --bins`, `cargo clippy -D warnings`, `cargo test --lib` (AGENTS.md).
