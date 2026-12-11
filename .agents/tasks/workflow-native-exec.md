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
- Integrated current base: `bd4093c1b68eb8a40fcbb12291088927e407adfb`.
- Latest checked main: `bd4093c1b68eb8a40fcbb12291088927e407adfb` (named steps, resume, reports and artifacts are integrated).
- Coordinator: ChatGPT; policy, composition, integration, acceptance and publication.
- Runtime and workflow contributors completed their separate code assignments.
- Independent security/durability and integration reviews of the main implementation are complete; CodeRabbit is reviewing all 40 changed files at `d080b0e0`, including the final authorization, replay/resume and recovery corrections.
- Current stage: PR #277 is ready for independent review; full Cargo-through-native-MCP acceptance is running on `d080b0e071435a542360f33b82cdbc656ea7e0b4`.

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
| Independent implementation and integration review | Approved before the last authorization follow-ups |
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
Access decisions are extracted into pure functions with an I/O-free table of
caller, owner, saved owner and instance combinations. This extraction had a RED
test before implementation; all 143 workflow module tests pass afterward.

Remaining fixture corrections align Codex receipt metadata with the existing
`thread/turns/list` reader, bind a strict Current-mode refusal to an explicit turn,
and exercise lazy ZCode parent registration after a confirmed child completion.
The sandbox cancellation fault now injects loss of the exact owned helper after
the durable stop reason, or observes that the supervisor already proved the tree
complete. It no longer assumes a graceful exit cannot report a legitimate program
result. The supported-host checkpoint `a1afecb1869475efaef2fe537867170d812435a3`
passes 67 native process, workflow, isolation, policy, MCP and callback tests
(zero failures; two separate opt-in acceptance/benchmark entry points). The
latest local pure-decision extraction also passes warnings-denied all-target
clippy and the HTTP binary build.

GitHub Actions independently built the published checkpoint in release mode and
passed all 882 library tests (17 existing ignored tests), all 18 HTTP tests and
the external MCP-door check. The separate Codex crash-recovery stand timed out
with an admitted intent and interrupted/completed native turns. The exact same
failure is present on the integrated main commit `951eca507d0a6eafcba4779e795eb087cdec48ac`;
this evidence does not make the overall CI run green. The feature run is
https://github.com/megamen32/agent-herder/actions/runs/48607135569 and the baseline
run is https://github.com/megamen32/agent-herder/actions/runs/48595143319.

Three follow-up edits to `launcher_scoped_profile.rs` remain local and are not
in the published branch: Codex metadata/summary turn responses, bounded failure
diagnostics and an explicit expected turn in the strict delivery refusal fixture.
The corrected Codex scenario passes locally. The strict-delivery scenarios still
need supported-host validation. The full Cargo/MCP gate remains open until these
corrections can be published and the final full run succeeds.

Automatic approval review also blocked publication of the pure access-decision
refactor in `workflows.rs`: the connector sends a complete file containing old
environment-specific fixture paths and identifiers. Exact public-baseline
comparison proves that neither follow-up introduces those values. Both complete
files require the specifically requested publication approval; no alternate
transport is used to bypass the rejection. The reviewed implementation remains
available at the published checkpoint above.

The next real MCP Git/Cargo run on the published checkpoint observed Git exit 0,
Cargo exit 101, no timeout/truncation, zero session bindings and zero adapter-home
entries. Cargo stopped after 878 passing library tests and four failures: one
lease-contention deadline and three private recovery-state fixtures. The result
is retained as a failed acceptance, not promoted to a passing full-suite gate.
Investigation exposed inherited service-manager file-creation permissions. A
new RED test created mode 0664 under mask 0002. The native-only launch boundary
now sets mask 0077; all 26 native IO tests are GREEN, including explicit proof
that legacy commands retain their existing mask. Supported-host confirmation of
the full Cargo workflow is still required after publishing this correction.
The 16 existing process-supervision tests, warnings-denied all-target clippy and
the HTTP binary build also pass after this native-only change.

Published correction: `5ace4b86a09584f81e48299b67eeed8eff2e8171`. On the isolated
supported host, 26 native IO tests, 16 process-supervision tests and both normal
MCP acceptance tests pass. The subsequent complete Cargo command, invoked by the
real MCP workflow with two test threads, passes all 882 library tests and reaches
`launcher_scoped_profile`: 73 passed, three failed, 11 existing ignored. The three
failures are exactly the Codex response and two strict-delivery fixtures whose
prepared corrections are awaiting publication approval. Cargo correctly returns
101; Git returns 0. No timeout or output truncation occurs. Observed workflow
session bindings and adapter-home entries remain zero; model/GPTAdmin integration
counts are zero by the absent-adapter fixture configuration. Later Cargo targets
are not claimed as executed by this fail-fast command.

An intervening single-thread run was aborted because an existing subprocess
fixture's exact READY-line handshake is incompatible with the serial libtest
output prefix. MCP cancellation of that attempt was not confirmed. Cleanup used
the known outer task cancellation and only the birth-identity-verified private
systemd execution unit; the unit was inactive with zero MainPID and no cgroup
members afterward. This aborted run is not counted as passing full acceptance.

The correction's GitHub Actions run also passes the release build, all 882 library
tests, 18 HTTP tests, external MCP-door check and Linux/macOS routing. Its separate
Codex recovery stand exhibits the same known main-baseline timeout:
https://github.com/megamen32/agent-herder/actions/runs/48614193371.

## Explicit publication approval and workspace recovery (2026-12-11)

The owner explicitly approved publication of both complete follow-up files after
being told why automatic review had blocked them. This resolves the approval
block above; it does not authorize merging or production deployment.

The local scratch checkout was pruned by environment maintenance. The published
feature branch and the isolated supported-host checkout survived. The pure access
refactor and its I/O-free regression table were recovered byte-for-byte: Git blob
`812c4a808572ac6693c0e6a3ab03c99666689302` matches the pre-prune evidence.
The three launcher fixture corrections were reconstructed from their recorded
intent; their new blob is `4f7faef5f0eb5f37bbf787f93f6c7408569d0be1` and is not
claimed to match the lost original bytes. A deterministic protocol probe confirms
empty items for metadata-only turn reads and populated summary reads. All three
launcher scenarios must pass again on the supported host before acceptance.

Upstream main has advanced to `bd4093c1b68eb8a40fcbb12291088927e407adfb`.
Its new workflow APIs must be integrated into this feature branch and covered by
regressions before the final suite. No new development agents are being launched.

## Integration with revisioned upstream workflows (RED checkpoint)

Published the explicitly approved follow-ups as `44005be2a987c5d05ecb5acc7d780eb622e60b32`.
The supported-host launcher suite confirms that all three corrected scenarios now
pass: 75 passed, one unrelated OpenCode discovery/recovery scenario failed, and
11 existing tests were ignored. That failure remains open for final validation;
the full Cargo gate is not claimed green.

The merge of main `bd4093c1b68eb8a40fcbb12291088927e407adfb` into this feature branch
requires native/revisioned-journal interoperation. New regressions cover native
receipt retention on resume, explicit refusal of changed native replay and
uncertain outcomes, wrapped error revisions, scoped `s.exec`, settlement order
through completed named steps, receipt issue revisions, and authorization on the
new artifact/resume entry points. This checkpoint deliberately records the RED
tests before those interoperation fixes. It is not a release candidate.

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
- [x] Targeted RED/GREEN and independent review of the main implementation.
- [ ] Final review of the last authorization and fixture follow-ups.
- [x] Full clippy, test-target compilation and binary builds.
- [x] Real MCP restart/replay/cancel acceptance with observed zero AI sessions.
- [ ] Passing full supported-host Cargo suite and real MCP Git/Cargo workflow.
- [x] Published feature branch.
- [x] PR to main opened as draft: https://github.com/megamen32/agent-herder/pull/277

Published implementation commit: `3111960d5b5de11fc2eb3e477ee5a0be597c09e1`.
Published authorization/callback checkpoint: `a1afecb1869475efaef2fe537867170d812435a3`.
Published native creation-mask correction: `5ace4b86a09584f81e48299b67eeed8eff2e8171`.
Draft PR: https://github.com/megamen32/agent-herder/pull/277. Machine-readable evidence
is in `workflow-native-exec-evidence.json`; user documentation is in
`docs/workflow-native-exec.md`. Only publication-safe technical evidence belongs
in these repository documents.

## Upstream integration RED evidence and fixes

The supported-host RED checkpoint `d140c5e7c3e6eea9f5ebc393016ecb633877344a`
compiled successfully. All six new journal/facade regressions failed for their
intended assertions; the extended cross-instance artifact/resume test also
failed (artifact lookup ran before authorization). Log:
`candidate-main-integration-red.log`. The earlier Node probe independently
reported `TypeError: s.exec is not a function`.

Fixes retain immutable native receipts during same-source resume, reject
source/rerun changes after native admission, surface uncertainty, preserve error
revisions through settlement wrappers, stamp native completions with the original
issue revision, expose scoped `s.exec`, and settle cached named steps in recorded
order. Artifact/resume now apply current owner/instance/native-policy checks.
The existing revocation fixture covers these new entry points, and the real MCP
restart/marker acceptance now uses scoped exec within a named step. GREEN and
full acceptance are still required on the published fix.

## Revisioned integration GREEN and remaining recovery regression

Checkpoint `2cd7e06993223d1d757c4c36825406fd475698a6` passes all 173 workflow
module tests, 11 workflow-native integration tests and both normal MCP acceptance
tests (two explicit acceptance/benchmark entry points are not selected here).
Warnings-denied all-target clippy, Herder/HTTP binary builds and HTTP library
tests pass. Log: `candidate-main-integration-green.log`.
GitHub Actions also passes release/core tests and Linux/macOS routing. The
separate fake-model Codex recovery job retains its known baseline failure:
https://github.com/megamen32/agent-herder/actions/runs/48719502072.

A Node comparison of the actual prelude against upstream demonstrated a legacy
microtask-order regression introduced by ordered named-step replay. The order of
the two following MCP calls was reversed. The correction applies ordered replay
only to sequenced native journals; the Node probe now matches upstream. A Rust
regression and a real MCP same-source resume/artifact marker check are added;
their supported-host GREEN is pending at this checkpoint.

The remaining OpenCode discovery test also fails when run alone with a private,
empty HOME. Network tracing proves no session-list request is sent. File/lock
tracing shows the first activated recovery scan loses the authority gate with
EAGAIN, then consumes the full 30-second scan interval despite never scanning.
The existing fixture's 12-second deadline exposes this production scheduling
race. No timeout or assertion is being relaxed. The page-interval decision is
first extracted unchanged and characterized; a new pure regression expects a
busy gate to retry on the next ordinary driver tick. This is a deliberate RED
checkpoint before changing that decision. Traces contain only isolated fixture
processes; no production profile or service was inspected or modified.

## Recovery scheduling RED and correction

The pure characterization passes on `df901895b6b617314f792d10ec167f63ee2f196d`;
the new contention regression fails exactly as intended (30 seconds versus
zero delay to the next existing tick). The legacy named-step Rust regression
also passes. Log: `candidate-recovery-cooldown-red.log`.

The correction changes only the pure decision for `GateError::Busy`: do not
consume the scan cooldown before a page was read. Every other outcome retains
the 30-second interval, including authorization/store failures. The existing
2-second driver owns retries; no new loop, scheduler, AI call, admission path or
stop behavior is introduced. GREEN of the pure table and the unchanged real
OpenCode recovery fixture is required on the next checkpoint.

The extended real MCP fixture is GREEN on the same checkpoint: explicit
same-source resume after a synthetic workflow failure returns the same native
execution identity; the marker appears once, the artifact is readable, observed
session/adapter counts stay zero, and restart/replay/cancellation still pass.
The two normal MCP tests pass; the full-project Cargo acceptance and benchmark
remain explicit entry points. No GPTAdmin or model adapter exists in this
fixture.

## Final candidate checks and review in progress

The unchanged OpenCode discovery/restart scenario is GREEN on
`d080b0e071435a542360f33b82cdbc656ea7e0b4` (4.99 seconds of test execution), as
are both pure recovery scheduling tests. All-target clippy with warnings denied,
Herder and HTTP binary builds, and both HTTP library tests pass. No timeout or
assertion was relaxed. Log: `candidate-final-gates-and-mcp.log`.

PR #277 was marked ready for review without merge or deployment. CodeRabbit's
existing repository integration is reviewing all 40 changed files, against main
`bd4093c1`; review request:
https://github.com/megamen32/agent-herder/pull/277#issuecomment-7611367010.
No new development agent or model-backed command session was created.

The full Cargo suite is executing inside the actual isolated MCP native workflow.
Its library phase has passed 926 tests with zero failures and 17 existing ignored
tests; subsequent binary/integration targets are still running. This partial
progress does not yet satisfy the full Cargo acceptance gate.

## Full acceptance result and fixture contention follow-up

The full MCP run on `d080b0e0` completed with Git exit 0 and Cargo exit 101.
All 926 library tests passed; the launcher target reported 74 passed, two failed
(OpenCode discovery and confirmed-wait replay), 11 existing ignored. Thus the
full gate remains open. The same 17 OpenCode tests pass together in an isolated
traced run. A complete launcher trace exposes other known-no-effect gate errors
in test-client assertions, including `wait_register` and read-only handoff
status. These are transient `scope_unavailable` / `effect: none` responses, not
permission to repeat an uncertain native effect.

The fixture's existing retry decision is extracted unchanged and a pure RED
matrix requires a stable key for retrying wait registration, rejects UNKNOWN,
and handles the existing read-only migration-busy response. The acceptance Cargo
command now uses `--no-fail-fast`, preserving failure exit status while collecting
all later target results instead of stopping at the first failing target. No
existing test deadline, ignore flag, assertion or production authorization is
relaxed.

## Independent review: corrections in progress

CodeRabbit reviewed `d080b0e0` and requested changes (review 6293819566).
The coordinator is verifying and correcting the findings directly; no new
development helpers are being created. Confirmed risks include causal replay
after a caught prerequisite error, sandbox environment values in launcher argv,
PID-namespace descendants, durable admission gaps, and cancellation after
supervisor loss or authority revocation. None of these are treated as acceptable
exactly-once limitations. The PR remains open; merge and deployment are forbidden.

The first review RED batch adds regressions for these boundaries plus invalid
UTF-8 process names, incomplete sandbox capabilities, worker spawn failure,
hash-only input admission, timer deadline preservation and status metadata.
Only the process-stat parser is extracted unchanged to permit an I/O-free test.
The previous fixture retry matrix is already RED on `a175d0fe`.

On `297619d1`, all 13 new review regressions failed for their intended reasons
(not compilation errors); eight existing matching library tests passed. Evidence:
`candidate-review-red.log`. The next candidate fixes those confirmed boundaries,
shares workflow wait authorization, and retains process uncertainty separately
from an empty-tree proof. Policy/core extraction and remaining review validation
are still in progress; this is not a claim that the full acceptance gate passed.

Candidate `aca6f100`: 99 library tests, 29 native IO tests, all 14 native workflow
tests and all eight policy tests pass. Five of six isolation tests pass; the
private-env test additionally observes bubblewrap's documented workspace `PWD`.
Its exact environment assertion is corrected to allow only the requested canary
and that known workspace value. No host environment is allowed. Remaining
library RED cases are included in the next focused run.

The next RED checkpoint extends the real MCP test to generic job aliases with
an unavailable AI adapter, requires actual descendant readiness/termination,
and uses a release file across the server restart. It also reproduces repeated
historical record reads in capacity admission. The planned capacity index lives
inside the existing execution store and its existing admission lock; no manager,
scheduler or independent job journal is added.

Checkpoint `6a8d2a19`: both new RED cases reproduce as intended. Capacity admission
fails while rereading a retired record; the real MCP generic job read returns
`owner_adapter_unavailable` despite a completed native run. All 14 library
`review_` tests pass, including the first-batch queue, corrupt-store, Unicode
process-name and timer cases. Evidence: `candidate-review-red2.log`.

The next candidate extracts policy and launcher decisions into I/O-free functions
and adds table tests; bounds capture diagnostics independently of termination;
routes generic aliases to the workflow registry; makes workflow-wait evidence
owner-bound; and limits native wait evidence to completion metadata so it cannot
bypass current-policy result reads. A conservative capacity index is persisted
before new records, and retains uncertain work. The accepted mixed native/AI STOP
test now includes a changed policy generation and a revoked fresh-launch grant.

Checkpoint `13568942`: all 15 matching library review tests pass; the native
selection passes 113 library, 31 process IO, 14 workflow, six isolation, eight
policy and two real MCP tests (four existing opt-in/Chrome exclusions). The
fixture retry decision also passes. The MCP run exercises Git, observed session
counts, stable execution identity across a release-file-controlled restart,
marker replay, generic job aliases and owned descendant cancellation.
Evidence: `candidate-review-green2.log`.

Clippy identified three mechanical issues in that checkpoint: two test modules
preceded production items and a timer condition was nonminimal. The follow-up
moves the test modules and simplifies the equivalent predicate, without lint
suppression. It also adds integration checks for a timer racing an exec with a
fully occupied owner slot, and for the isolated helper's final deadline check.
The admission retry documentation now explicitly preserves the original CPU
limit and the original JSON argument representation as required by the existing
run-key contract. The full Cargo/MCP gate and refreshed independent review
remain outstanding.
