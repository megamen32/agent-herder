# Workflow engine without a Codex owner

Status: plan, 2026-12-09. Main 5b3764ea.

## Why

The owner stopped using Codex as a worker (09.12). The workflow engine still lives only inside the
Codex owner: `owner_launch.rs` builds `WorkflowApplication::open(..).with_host(WorkflowHost{..})`
with a `CodexWorkflowReader`. The OpenCode owners (`owner_native_opencode.rs`, `owner_opencode.rs`)
open only the workflow job store (`open_jobs`) for waits. On an OpenCode-only profile,
`workflow_save/run/status` answer `unsupported`.

The engine also shares the Codex owner's request admission. On 09.12, codex-local answered
`owner_busy` to `workflow_get/save/list` for 18+ minutes while its slots were held by Codex child
work. A workflow could not even be saved.

## Goal

1. `workflow_save/get/list/run/status/cancel` work on an OpenCode owner, with no Codex owner in the
   profile. `ask()` steps run on that OpenCode instance, and on other instances through the fleet
   port, as they do today.
2. Workflow control calls never wait behind child-session work: a busy owner still answers
   `workflow_status` and `workflow_save` at once.

## Steps

1. **Shared host builder.** Move the `WorkflowHost` assembly out of `owner_launch.rs` into one
   function that takes the owner's create/deliver ports, create resolver, completion reader,
   instance id and workspace. The Codex owner calls it with `CodexWorkflowReader`. No behaviour
   change for Codex.
2. **OpenCode completion reader.** `impl WorkflowCompletionReader` for the OpenCode owner(s) that
   are live (check which of native/AHAP serves `opencode-noticeplace-local`; do both if both are
   used). `observe()` must give:
   - `terminal_turn = true` only when the last assistant message of the turn has finished
     (completed time / finish reason stop) and no tool part is still running;
   - `last_assistant` = the final text of that message, never an intermediate one;
   - `activity` = the newest part time, so the idle probe of section 5 works;
   - `read_error` mapped through `workflow_read_error` (unavailable vs. transient).
   `mutation_finished()` uses the owner's request-key receipt if it has one, otherwise the
   default.
3. **Wire the engine into the OpenCode owner.** Build `WorkflowApplication` with the shared host,
   `start_tick()`, `attach_reads`, and route the workflow tools to it exactly like the Codex owner
   does. Same store files next to `policy.db`, so nothing to migrate; workflows saved on
   codex-local stay there and are re-saved by hand on the OpenCode instance.
4. **Separate admission for workflow control.** In `mcp/transport.rs` admission, give
   `workflow_save/get/list/status/cancel` (and `job_get/job_list` on workflow jobs) their own
   small pool, or no slot at all, so they never queue behind session work. `workflow_run` takes a
   slot only for its synchronous part. When a call is refused as `owner_busy`, the reply carries
   `retry_after_ms` and the labels of the requests holding the slots.
5. **Docs.** `example.api` and the tool descriptions say that any owner with a workflow engine
   serves workflows, and how to pick it (`instance_ref`).

## Tests

- Unit: the OpenCode reader on fixture message lists: an intermediate assistant message mid-turn
  gives `terminal_turn=false`; a finished turn gives the final text; a running tool part keeps it
  non-terminal; a read failure becomes `read_error`.
- Wiring test (like `tests/wait_register_wiring.rs`): the OpenCode owner builds a host and starts
  the tick.
- Admission: with every session slot held, `workflow_status` and `workflow_save` still answer.
- Codex owner tests stay green unchanged.

## Live check (isolated dev instance, docs/dev-instance.md)

Profile with only an OpenCode owner, no Codex. Save
`export default async function main(){ return await ask("Reply with exactly PONG", {route:[{model:"opencodex/gpt-6.2-sol"}]}); }`,
run it, `workflow_status` reaches `completed` with result `PONG`. While that ask runs, a second
`workflow_status` answers within 2 s. Stop the instance and leave no processes.

## Out of scope

Where `run_step` and completion polling execute (owner runtime thread vs. `spawn_blocking`): the
parallel branch `codex/workflow-engine-a` moves them; this work must not move them either way, so the
two merge cleanly.


Section 4 (compact status, inbox, messages into a running workflow) of
`workflow-effort-review-schema.md` comes next, on top of this.
