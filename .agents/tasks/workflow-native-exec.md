# Native workflow execution

## Task, scope and outcome

Implement the owner's Agent Herder specification: TypeScript `exec()` must run
local programs through Rust without GPTAdmin, AI sessions or model calls, reuse
the existing process runtime and journal, and provide durable identity, recovery,
authorization, isolation, resource limits, cancellation and parallel replay.
Development must demonstrate RED/GREEN, preserve legacy workflows, complete real
isolated MCP acceptance, and publish a branch and PR without merge/deployment.

**Implementation and mandatory acceptance are complete.** The feature branch is
published and [PR #277](https://github.com/megamen32/agent-herder/pull/277) is open
and ready for review. All 17 CodeRabbit findings have been resolved by the
reviewer after corrections. The full Cargo suite executed through native MCP
returns exit 0. No production deployment or merge was performed.

The native benchmark is measured. A three-way performance comparison remains
unavailable because there is no comparable historical AI/GPTAdmin command
baseline; no model quota was spent and no speedup is claimed. A separate existing
GitHub fake-Codex crash-recovery stand has a documented baseline failure; its
latest run is recorded separately from the passing native acceptance.

## Checkout and responsibilities

- Repository: `megamen32/agent-herder`.
- Branch: `feat/workflow-native-exec`.
- Worktree: `/workspace/scratch/1fe689c73f88/workflow-native-exec`.
- Isolated dev checkout: `/home/roomhacker/hnx-261210/repo` on server-44.
- Integrated and rechecked main: `bd4093c1b68eb8a40fcbb12291088927e407adfb`.
- Final validated source: `b0dc812a4e714f7c71d4e489149f84f8a5e091e2`.
- Current stage: implementation, acceptance and PR publication complete; separate baseline/CI debt recorded below.
- Coordinator: ChatGPT, responsible for integration, policy, verification and publication.
- Original contributors: `/root/process_runtime`, `/root/workflow_engine`,
  `/root/durability_review`. Their bounded assignments are complete. The
  coordinator completed all later corrections and validation alone, as requested.
- Independent PR reviewer: CodeRabbit; 17/17 inline threads resolved.

The owner explicitly approved publication of the two follow-up files previously
blocked by automatic approval review. GitHub connector publication uses ordinary
fast-forward commits with an expected-head lease. Merge and production rollout
remain outside the authorization.

## Architectural audit and decisions

The audit covered `workflows.rs`, `process/{worker,storage,types,linux}.rs`, process
resources/bindings/automation, scoped stopping, MCP routing/catalogue, existing
workflow journal, `git`, `mcp`, `wait`, `sleep`, process registration and recovery.
Current main's named steps, reports, artifacts and revisioned resume are integrated.

1. Extend `ExecutionStore`, `herder_process_worker`, existing process supervision,
   result artifacts and workflow `JobRegistry`. There is no second process
   manager, scheduler, journal or public MCP exec tool.
2. Add optional native IO to `StartRequest`. Requests with `io: None` retain their
   prior serialization, fingerprints, permissions and process behavior.
3. Native argv goes directly to `tokio::process::Command`; a shell is used only
   when explicitly named. Stdin is bounded; stdout and stderr drain concurrently
   after truncation. Invalid UTF-8 is replaced within the retained byte limit.
4. Bind execution to principal, owner instance, node, workflow run, journal key,
   canonical parameters and policy generation. Persist an absolute deadline.
   Reuse immutable completion receipts, observe live executions and refuse
   automatic repetition when launch or completion cannot be reconciled.
5. Keep argv/stdin/environment values out of workflow pending snapshots and
   diagnostics. Private input uses the existing process store and is removed
   when consumed; the journal keeps bounded result references.
6. Default native capability off. A protected trusted profile grants exact
   nonroot UID/GID, managed environment, canonical workspace roots and limits.
   No ambient provider secrets, privilege elevation or implicit AI fallback.
7. Reuse bubblewrap with pinned mount descriptors, private argument/environment
   transport, protected runtime paths and required-capability checks. Required
   sandboxing fails closed. Explicit `trusted_user` mode is not a filesystem sandbox.
8. The same worker binary supplies an internal sandbox spawn/wait helper. The
   existing outer worker retains durable lifecycle and owned-tree authority;
   the helper distinguishes launch failure, actual signals and descendant exit.
9. Persist common completion order for all helpers in new native-enabled runs.
   Legacy journals retain their representation. Native same-source resume keeps
   all causal decisions; changed source/rerun after native admission is rejected.
10. Drain native siblings before publishing early workflow success/failure.
    Persist finalization and accepted STOP. Confirm termination with process birth
    identity, owned groups/units and existing reconciliation; leave unrelated
    processes untouched. Accepted cancellation can complete after policy revocation
    without granting fresh execution or result access.
11. Count potentially live work from the existing execution store, including
    legacy operations and unknown outcomes. Maintain its conservative active
    index under the existing admission lock, retiring only confirmed receipts.
    Preserve timer deadlines and allow due timers to settle during slot pressure.
12. Publish each workflow claim before starting guest code. On an unconfirmed
    post-rename claim, release the existing owner lease because that continuation
    has not started. Existing ticks recover only unowned Running records through
    the same lease and saved journal. Active owners cannot be taken over. First
    claims retain source/journal; poll claims retain answer and cursor atomically.
13. Put policy validation, identity/options/path decisions and lifecycle decisions
    in pure functions; keep filesystem, process, clock and signalling effects at
    existing runtime boundaries.

Default limits: 120-second command timeout, 60-minute maximum, 64 KiB combined
retained output, 1 MiB stdin, four processes per workflow, eight per owner and 32
in the shared runtime. Trusted configuration controls maxima; workflows can only
request stricter bounds. Resource waiting allocates no AI session.

## RED/GREEN record

Earlier implementation checkpoints and exact log hashes remain in
`workflow-native-exec-evidence.json` and Git history. Important regressions include
native IO admission, default denial, Unicode/binary capture, argv literalness,
owner/policy changes, path replacement, private umask, sandbox setup/descendants,
mixed Promise replay, cancellation/finalization, native result access through
job aliases and waits, and current-main named-step/resume compatibility.

| Regression | RED | Verified correction |
| --- | --- | --- |
| Review batch: environment transport, process names, sandbox lifetime/deadline, causal replay, policy and cancellation | `297619d1`, 13 failing cases | `aca6f100`, then `13568942` and final full suite |
| History rescan and generic MCP job aliases without an AI adapter | `6a8d2a19` | `13568942`; actual MCP acceptance passes |
| Legacy-only capacity admissions retain completed entries | `f2b23fe9` | `06053950`; all 33 native IO tests pass |
| Keyed registration receives `authority_busy`, `effect: none` | `f2b23fe9` | `06053950`; pure retry table and actual two-account/restart fixture pass |
| Directory sync fails after a claim's rename | `581c2788`, initial and poll claims stuck Running | `b0dc812a`; both journal formats recover without restarting the owner, one report, cursor retained |
| Live owner must prevent claim takeover | Control passed before correction | Remains passing with the existing owner-file lease |

The retry fixture repeats only a known no-effect response with the identical
stable request key and arguments. Unknown effects and authorization failures are
not retried. No existing assertion, timeout or test is disabled to obtain GREEN.
The post-rename injection is per registry and compiled only into unit tests.

## Final verification

Validated source: `b0dc812a4e714f7c71d4e489149f84f8a5e091e2`.

| Gate | Result |
| --- | --- |
| Full `cargo test --locked --no-fail-fast --manifest-path crates/herder/Cargo.toml` through native MCP | **1,344 passed, 0 failed, 40 ignored; exit 0** |
| Library within that full suite | 949 passed, 0 failed, 17 existing ignores |
| Legacy launcher compatibility | 77 passed, 0 failed, 11 existing ignores |
| Native IO / workflow execution / sandbox / policy targets | 33 / 15 / 6 / 8 passed |
| Existing process supervision | 16 passed |
| Normal real MCP restart/replay/cancel and observed-count tests | 2 passed |
| Explicit full-project MCP acceptance | Passed separately; real Git exit 0, real Cargo exit 0 |
| Explicit native benchmark | Passed, five samples |
| `cargo clippy --locked --manifest-path crates/herder/Cargo.toml --all-targets -- -D warnings` | Passed |
| Herder binary build | Passed |
| HTTP binary build and library tests | Passed; 2 HTTP library tests |
| `git diff --check` | Passed |
| Independent PR review | All 17 CodeRabbit inline threads resolved |

The 40 default-suite ignores consist of 38 existing optional/external tests and
the two explicit native acceptance/benchmark entry points, both run separately
and passing. The 1,344 count excludes the nested exact-test subprocess summary.
No external model quota was used for skipped fixtures.

Final gates log: `candidate-claim-final-gates-and-mcp.log`.
SHA-256: `aff1219ef2125b96de76694cb612c1f9c59690fd676b453b6c1aba7bec21c126`.

## Real MCP acceptance evidence

The dev instance runs as `roomhacker` (UID/GID 1000), with private HOME/TMPDIR,
registry, authority, process/result directories and a protected owner profile.
Rust 1.96.1, Node 22.23.1 and bubblewrap 0.6.1 are installed in the isolated test
environment. Production configuration and services were not changed. The full
Cargo workflow explicitly uses trusted-user execution; sandbox denial/escape and
isolation behavior are verified by the separate bubblewrap regression target.

The actual stdio MCP tests exercise save/run/status/cancel, `example.api`, job
aliases, no-AI-host operation, Git, Cargo, durable restart, replay, same-source
resume and artifact readback. A file gate proves the worker is still running
when the owner is restarted; its execution identity is retained. The unique
marker appears once. Cancellation confirms disappearance of the exact descendant
birth identity and leaves an unrelated control process alive.

Full project run: `job-f66d195e4734bd8dba64c8360a74feae0153bc192d2b603aad8efc606a3d149e`.

- Git: `exec-ebf6ae74c4b17ddabfa29ac37104d7305210b366316dfd2c32728edec08c7fb9`, exit 0.
- Cargo: `exec-b97ded836df12aa47d1fd04fc7097f0cf4b014654e32f95c3a075b5e40eb7d2c`, exit 0.
- Observed workflow time: 495,664 ms; Cargo process time: 490,615 ms.
- No timeout, cancellation or output truncation in this full run.
- Observed SQLite session bindings: 0. Observed adapter-home entries: 0.
- Model and GPTAdmin integration calls: 0 by construction of the absent adapter
  and relay. These are configuration-derived counts, not packet-capture results.

The receipt observer is itself tested against two database bindings and two
adapter entries, ensuring that the reported zeroes are measured rather than
constants. GPTAdmin briefly failed while results were being read; the existing
durable task result was retrieved after recovery without rerunning the workflow.

## Performance measurement and limits

Five native `/usr/bin/true` samples on the validated source:

| Metric | Minimum | Median | Maximum |
| --- | ---: | ---: | ---: |
| Admission to process start | 111 ms | 360 ms | 826 ms |
| Observed workflow wall time | 3,171 ms | 3,626 ms | 4,081 ms |
| Process duration | 3 ms | 3 ms | 3 ms |
| Herder CPU | 0.23 s | 0.25 s | 0.30 s |
| Herder peak RSS | 46,120 KiB | 46,524 KiB | 46,824 KiB |
| Serialized metadata journal | 635 bytes | 635 bytes | 635 bytes |
| Stdio MCP requests | 5 | 5 | 6 |

Workflow wall time includes the existing scheduler and 500 ms status polling.
CPU/RSS cover the Herder process, not its workers/compiler descendants; RSS is
its lifetime high-water mark. Journal bytes cover `metadata.journal`, not all
registry and process artifacts. Network packets were not measured. The native
fixture requires zero model calls, tokens, AI sessions or GPTAdmin integrations.

No comparable AI-session or GPTAdmin-workflow historical measurements are
available. The three-way comparison is explicitly incomplete, and no acceleration
factor is claimed. The benchmark log is `candidate-final-native-benchmark.log`,
SHA-256 `f789cf3699d81776bd82d1a6086dd48fea004dfbbf6fee7ee8b6a6c6bc803a16`.

## Independent review and GitHub CI

`workflow-native-exec-review.json` records every finding URL, correction and test.
The reviewer resolved all 17 threads, including private environment leakage,
non-UTF8 process identity, descendant lifetime, final deadline, causal resume,
wait authorization, queued recovery, resource-starved timers and claim durability.

[Source CI run](https://github.com/megamen32/agent-herder/actions/runs/48735808969):
core/release/MCP-door and Linux/macOS routing pass. The separate fake-Codex
recovery stand fails at the same admitted-intent/crash-receipt timeout previously
observed on main. The exact current and baseline URLs and failure signatures are
retained in the JSON record. Overall CI is therefore red; this pre-existing
stand failure is not hidden or represented as a passing native acceptance gate.

## Deliverables and remaining boundaries

- [x] Typed API and `example.api` declarations.
- [x] Existing Rust runtime and journal reused; local execution independent of GPTAdmin/AI.
- [x] stdin, stdout/stderr, exit status, Unicode, binary capture and literal argv.
- [x] Durable identity/recovery; uncertain effects are never automatically repeated.
- [x] Parallel/mixed execution, stable replay, deadlines and owned-tree cancellation.
- [x] Trusted authorization, exact nonroot identity, isolation and shared limits.
- [x] Legacy workflow/process compatibility and all new regressions GREEN.
- [x] Full Cargo, all-target Clippy and binary builds GREEN.
- [x] Actual isolated MCP Git/Cargo/restart/replay/cancel acceptance GREEN.
- [x] Independent review completed; 17/17 findings resolved.
- [x] Documentation, task evidence, branch publication and PR completed.
- [ ] Three-way performance baseline comparison: unavailable without comparable historical data.
- [ ] Overall GitHub CI green: separate existing recovery stand tracked independently.
- Merge and production deployment require separate authorization and were not performed.
