# Native workflow execution

## Task and authorization

Implement the owner's native Rust workflow execution specification: typed
`exec()` with literal argv, stdin and controlled environment, bounded output,
durable identity and recovery, owned-tree cancellation, authorization/isolation,
resource limits, true parallel execution, and real MCP acceptance without AI
sessions, model calls or GPTAdmin in the native execution path.

Publish `feat/workflow-native-exec` and open a PR to `main` after acceptance and
independent review. Merge into `main` and production deployment are explicitly
excluded. Existing `ask`, `mcp`, `git`, `herder` and `wait` contracts must remain.

## Checkout, responsibilities and current stage

- Branch: `feat/workflow-native-exec`.
- Worktree name: `workflow-native-exec`, an isolated development checkout.
- Original base: `b87cd5547c5b5d31ce6cb26bdd494774a9e4b677`.
- Integrated current base: `951eca507d0a6eafcba4779e795eb087cdec48ac`.
- Coordinator: ChatGPT; policy, composition, integration, acceptance and publication.
- Runtime and workflow contributors completed their separate code assignments.
- Independent security/durability and integration reviews are complete.
- Current stage: final supported-host full-suite acceptance and publication.

The native implementation, targeted regressions, warnings-denied clippy and
binary builds pass. Full acceptance remains open until the real Git/Cargo MCP
workflow completes with Cargo exit code zero. Baseline comparisons are diagnostic
evidence and do not replace that gate.

## Architectural audit and decisions

1. Reuse `process::ExecutionStore`, `herder_process_worker`, immutable completion
   receipts, existing process supervision and workflow `JobRegistry`. Do not add a
   second process manager, scheduler, journal or public MCP exec tool.
2. Extend existing `StartRequest` with optional native IO. Omitted IO preserves
   old request serialization and parameter hashes. Existing automation requests
   explicitly keep `io: None`.
3. Use the existing configured execution store and worker. Shared admission counts
   all unfinished existing-runtime operations, including uncertain outcomes.
4. Persist the authenticated owner, owner instance, node, policy generation, run,
   step and canonical parameter hash. Recheck authority on recovery and cancellation.
5. Keep argv, stdin and environment out of pending workflow snapshots and journal
   diagnostics. Store private input once, remove it when consumed, and keep bounded
   output in existing process-result artifacts. Load results lazily by receipt.
6. Default native capability off. Require a protected explicit grant, exact
   nonroot UID/GID, managed environment and approved canonical cwd roots. Reuse
   the existing bubblewrap construction. Required isolation fails closed.
7. Pin mount paths component by component. Reject symlink escapes, overlapping
   private/runtime paths, writable supervisor binaries, nested writable roots and
   host virtual-filesystem mounts that would undermine sandbox isolation.
8. The same worker binary has an internal sandbox spawn/wait mode for a positive
   launch acknowledgement and raw wait status. The existing outer worker retains
   admission, durable state, deadlines and process-tree authority. Missing proof
   requires reconciliation; it never authorizes replay.
9. Preserve common completion order for every helper in new native-enabled runs.
   Persist journal settlements before JavaScript continuation. Legacy journals
   keep their previous behavior.
10. Drain native siblings when a workflow returns or throws early. Save the final
    intent, confirm native termination, then publish the intended result. Explicit
    STOP supersedes finalization. Automatic native cleanup does not stop completed
    AI work.
11. Preserve the integrated upstream create/recover-only, poll-claim,
    schema-correction and confirmed-stop invariants. Cancel native operations
    before waiting for an inflight AI dispatch; explicit STOP still reconciles AI.
12. Linux process identity uses birth information and verified process handles.
    A process-tree enumeration fallback validates parent/child identities; PID
    disappearance alone is never permission to repeat an external effect.

## RED/GREEN evidence

The implementation was developed through failing regression tests and subsequent
fixes. Representative recorded RED cases:

- Native process IO was rejected as an unknown request field.
- Workflow exec declarations, default denial and owner checks were absent.
- Cancellation state was lost on reopen; nested and mixed parallel replay changed
  step identities.
- Input serialization overflowed the private reader bound for control characters.
- Missing retained output was incorrectly accepted as an empty successful result.
- Sandbox launch failure and signals were flattened into ordinary exit codes.
- Mount ancestor replacement, overlapping writable roots and false sandbox setup
  acknowledgements were insufficiently rejected.
- Automatic native finalization attempted to stop a completed AI step.
- The upstream inflight AI guard postponed native cancellation during integration.
- Acceptance receipts used constant session counts before observing the database.

Each case now has a passing regression. The receipt observer also runs against a
fixture with two database bindings and two adapter-home entries, proving that it
returns measured counts rather than assumed zeroes.

| Current candidate check | Result |
| --- | --- |
| Full clippy, all targets, warnings denied | PASS |
| Compilation of every Herder test and binary target | PASS |
| HTTP binary build | PASS |
| Workflow/native and upstream lifecycle regressions | 25 passed |
| Native IO, legacy process supervision, workflow integration, isolation, MCP and policy targets | 66 passed; 2 explicit full-acceptance/benchmark tests not selected |
| Three corrected legacy compatibility targets | 76 passed; 1 pre-existing real-model canary ignored |
| Independent implementation and integration review | Approved |
| Full supported-host feature suite | Pending |
| Full real MCP Git/Cargo acceptance | Pending |

Existing ignored tests were not enabled when they required separately authorized
external model or infrastructure access. No new skip or ignore hides a regression.
The full-project Cargo acceptance and benchmark are deliberately explicit test
entry points; the former must run outside a parent Cargo lock.

## Real MCP acceptance

The actual stdio MCP fixture uses a protected owner profile with no AI adapter or
GPTAdmin relay. Passed checks include API discovery, workflow save/run/status,
real Git execution, killing and restarting the workflow server while its worker
runs, reuse of the same execution, one unique marker, repeated result reads,
cancellation of detached descendants, and survival of an unrelated process.
SQLite session bindings and adapter-home entries are observed as zero.

The initial full Git/Cargo workflow returned real Git exit 0 and Cargo exit 101 as
ordinary process results. The local baseline had the same platform-dependent
failures; its one additional candidate timeout passed when run separately.
A supported-host baseline confirms the environment can pass the library suite.
The latest baseline full run also exposes old integration fixture expectations;
those are being corrected without changing their production contracts.

## Compatibility corrections

The required all-target gate exposed existing stale fixtures and lints. Minimal
style-only corrections preserve behavior. Test-only corrections cover public
structured errors, terminal unsupported waits, the actual one-create count,
capability-authorized Queue behavior, explicit STOP before create commit, and
benchmark output under its own private fixture directory. They retain or
strengthen assertions for no duplicate effects, no unauthorized admission and
no leaked attachment/native diagnostic material.

The first supported-host candidate run passed the basic real MCP scenario and
the isolation, workflow-exec, policy and legacy supervision targets. It exposed
a shared-owner legacy workflow access regression: the new instance check also
restricted workflows without native capability. A new focused test failed RED;
the corrected boundary keeps legacy same-principal access while preserving exact
instance checks for native-enabled runs. All 142 workflow module tests then
passed, including a separate native cross-instance denial regression.

A separate RED test demonstrated that the generic `job_get`, `job_cancel` and
`job_list` path could bypass native-policy revocation. These aliases now apply
the same principal, native instance and current-policy checks; listings filter
inaccessible runs before applying their limit. The real revoked-policy output
test is GREEN and verifies that the registry bytes remain unchanged.

Remaining fixture corrections align Codex receipt metadata with the existing
`thread/turns/list` reader, bind a strict Current-mode refusal to an explicit turn,
and exercise lazy ZCode parent registration after a confirmed child completion.
The sandbox cancellation fault now injects loss of the exact owned helper after
the durable stop reason, or observes that the supervisor already proved the tree
complete. It no longer assumes a graceful exit cannot report a legitimate program
result. All 25 process IO tests and the corrected Codex fixture are GREEN locally;
supported-host confirmation of the remaining adapter fixtures is in progress.

## Measurement definitions and limitations

Five native `/usr/bin/true` samples measured admission-to-spawn at 31–995 ms,
workflow wall time at 2.679–3.554 s, process duration at 1–203 ms, the guest elapsed
budget at 8–11 ms, Herder process CPU at 0.12–0.20 s and Herder peak RSS at 43956–44652 KiB.
The serialized `metadata.journal` value was 612 bytes per sample.

These wall times include the existing scheduler and 500 ms client polling. Guest
elapsed budget is not OS CPU time. Herder CPU/RSS excludes worker and whole-tree
resource totals. The journal measurement excludes other registry fields and
process artifacts. No packet capture was performed. Zero model/GPTAdmin calls
follow from the fixture's absent integrations; zero sessions are independently
checked in the database.

No comparable historical AI-session or GPTAdmin-workflow measurements were
available for this task. No model quota was used to manufacture a comparison,
and no speedup is claimed. The three-way performance comparison remains partial.

## Remaining gates and publication

- [x] Typed API, native Rust execution and existing runtime reuse.
- [x] Stdin/output/exit status, bounded concurrent IO and literal arguments.
- [x] Durable replay, explicit uncertainty, absolute deadline and owned cancellation.
- [x] Explicit authorization, isolation and shared resource limits.
- [x] Parallel/mixed workflow replay and legacy helper compatibility.
- [x] API reference and user documentation.
- [x] Targeted RED/GREEN and independent review.
- [x] Full clippy, test-target compilation and binary builds.
- [x] Real MCP restart/replay/cancel acceptance with observed zero AI sessions.
- [ ] Passing full supported-host Cargo suite and real MCP Git/Cargo workflow.
- [x] Published feature branch.
- [ ] PR to main.

Published implementation commit: `3111960d5b5de11fc2eb3e477ee5a0be597c09e1`.
Follow-up compatibility corrections are under validation. PR: pending. Machine-readable evidence
is in `workflow-native-exec-evidence.json`; user documentation is in
`docs/workflow-native-exec.md`. Only publication-safe technical evidence belongs
in these repository documents.
