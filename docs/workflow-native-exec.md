# Native workflow processes

`exec()` runs a local program through Herder's existing Rust process runtime.
It does not create an AI session, call a model, contact BezHands, or fall back to
an agent. Use `mcp()` for external tools and `ask()` / `agent()` for model work.
The first version supports local execution on Linux; the workflow stays on its
own owner node.

```typescript
export default async function main(args: { worktree: string }) {
  const [git, tests] = await Promise.all([
    exec({ argv: ["git", "diff", "--check"], cwd: args.worktree }),
    exec({
      argv: ["cargo", "test", "--locked", "--manifest-path", "crates/herder/Cargo.toml"],
      cwd: args.worktree,
      timeoutMs: 1800000,
      maxOutputBytes: 65536,
    }),
  ]);
  if (tests.exitCode !== 0) throw new Error(tests.stderr);
  return { git, tests };
}
```

The TypeScript declarations are available through `workflow_get("example.api")`.
The existing `workflow_save`, `workflow_run`, `workflow_status` and
`workflow_cancel` tools are the public interface; there is no separate public
exec MCP tool. Native workflows can run without a `WorkflowHost` or an AI
session binding when the trusted owner launcher supplies a native executor.
The generic job entry points (`workflow_status` and `workflow_cancel` with
`job_id`, `workflow_runs` with `jobs: true`; formerly `job_get`, `job_cancel`
and `job_list`) enforce the same
native owner and current-policy checks. Listings omit inaccessible runs before
applying their limit. Legacy workflows without native capability keep their
existing same-principal access across owner profiles.

## Arguments and results

`argv` is a nonempty array. Arguments pass directly to the operating system;
spaces, wildcard characters, `$()` and semicolons are ordinary argument bytes.
A shell runs only when it is explicitly named in `argv`. `cwd` defaults to the
configured workspace. `stdin` supplies UTF-8 bytes and then closes the pipe.
`env` can override only names allowed by the trusted profile. Herder's ambient
environment and provider tokens are not passed to the command.
Native commands start with `umask 077`, so newly created files and directories
are private by default regardless of the worker service manager's mask. A
program can explicitly adjust its own mask or file permissions. Legacy process
requests keep their existing behavior.

The result contains `executionId`, `exitCode`, `signal`, `stdout`, `stderr`,
`durationMs`, `timedOut`, `cancelled`, `truncated`, `stdoutBytes` and
`stderrBytes`. Nonzero exit codes resolve normally. Both output streams are
drained concurrently, including after the retained output cap is reached.
Counters measure original bytes; retained strings use UTF-8 replacement for
invalid sequences and stay within the combined byte cap. A workflow decides
whether to return output, inspect the exit code, or throw an error.

Authorization, invalid configuration, spawn and reconciliation failures reject
with an `Error` carrying a stable `code` and, when available, `executionId`.
These are different from a program that starts and exits unsuccessfully.

| Code | Meaning |
| --- | --- |
| `exec_not_authorized` | The request is not owned by the active owner, or its authority/policy changed |
| `exec_invalid_arguments` | Invalid `argv`, environment, stdin or requested limit |
| `exec_invalid_cwd` | Workspace is outside the configured canonical roots |
| `exec_isolation_unavailable` | Required process isolation cannot be established |
| `exec_spawn_failed` | Supervisor or program could not be started |
| `exec_resource_exhausted` | Existing runtime capacity is unavailable; workflow calls wait for a slot |
| `exec_reconcile_required` | Original outcome cannot be proven; automatic repetition is forbidden |
| `exec_idempotency_conflict` | Parameters changed under an existing execution identity |

## Trusted configuration and isolation

On Linux, the authenticated owner can use `exec()` by default, without an
additional BezHarness grant, a separate process installation, a model or
BezHands. The normal owner boundary still applies: the trusted local stdio
launcher and the HTTP listener with owner OAuth/OIDC can use this default.
HTTP without that authentication does not gain a shell by default.

The command runs under BezHarness's existing Linux service account, retaining
its UID, GID, supplementary groups and service restrictions. The default does
not run as root and is **not a filesystem sandbox**. Configure the systemd
service's Linux user for different OS permissions. Commands start in the
profile's normal working directory unless given another accessible directory.
The inherited service environment is not passed wholesale to commands.

An existing explicit `native_exec` entry retains its previous behavior,
including an explicit opt-out or a Bubblewrap sandbox. For this optional mode,
configure the protected owner profile and the existing shared
`ProcessRuntimeConfig` as before:

```json
{
  "enabled": true,
  "uid": 1000,
  "gid": 1000,
  "allowed_cwds": ["/home/example/dev-workspace"],
  "default_cwd": "/home/example/dev-workspace",
  "env": {"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"},
  "allowed_env": [],
  "isolation": {
    "kind": "bubblewrap",
    "executable": "/usr/bin/bwrap",
    "read_only": [],
    "network": false
  }
}
```

Use paths that exist on the selected node. The exact launcher field and existing
runtime path are shown in the owner profile schema. Native commands use the
service's assigned, nonroot UID/GID; mismatched identities are rejected, and no
automatic privilege change takes place. Workspace roots must be canonical
absolute paths. Parent traversal, symlink escape and overlaps with private
owner/runtime state are rejected.
Custom mount roots beneath `/proc`, `/sys` or `/dev` are rejected. Those virtual
filesystems belong to the isolation boundary and cannot be supplied as ordinary
workspace or read-only mounts.

`bubblewrap` reuses Herder's isolation helper and fails closed if the sandbox is
unavailable. The trusted configuration also supports
`{"kind":"trusted_user"}` for explicitly trusted code under the assigned OS
account. That mode is **not a filesystem sandbox**: `argv` and `cwd` checks do
not prevent a program from reading other files accessible to that OS account.
Use a distinct service account or the required sandbox for untrusted authors.

The capability does not introduce secret storage. Do not put credentials in
workflow source or arguments, which are already part of the workflow definition
and replay inputs. Use only an existing explicitly authorized credential
mechanism when one is required. Native input values are kept in the existing
private process store, not copied into pending-call snapshots or diagnostics.
Commands control their own output, so a command that prints a credential will
include that value in its bounded result.

For sandboxed execution, the same Rust process-worker binary has an internal
spawn-and-wait mode inside the sandbox. Its private receipt distinguishes a
failed program start from a legitimate nonzero exit and preserves the actual
termination signal. The outer existing worker retains the process store,
absolute deadline and cancellation authority; the inner helper cannot access
those control files. This is an internal execution detail, not a public MCP
operation or an additional process manager.

## Limits

| Setting | Default |
| --- | ---: |
| Command timeout | 120 seconds |
| Maximum requested timeout | 60 minutes |
| Combined retained stdout and stderr | 64 KiB |
| stdin | 1 MiB |
| Concurrent executions per workflow | 4 |
| Concurrent executions per owner | 8 |
| Concurrent executions in the shared process store | 32 |

Trusted configuration controls the limits. A workflow may request a smaller
timeout or output cap; it cannot exceed the configured maximum. Reservations
are checked against the existing execution store, including other active
process-runtime users. A full slot limit leaves the workflow suspended. There
is no AI session allocated while it waits.

Capacity admission maintains a conservative index of potentially active records
inside that store, under the existing admission lock. A reference is durable
before its launchable record; only a verified empty-tree receipt retires it.
Old stores are indexed once instead of rescanning all completed history for
every command. Pending timer deadlines are also preserved while a native call
waits for capacity, so a ready `sleep()` can settle a competing `Promise.race`.

## Durable execution and cancellation

An execution is bound to the authenticated principal, owner instance, workflow
run, journal position, canonical parameter hash and trusted policy generation.
The workflow persists a sanitized pending snapshot before process preparation.
The process runtime persists preparation before its detached supervisor starts
the program. The supervisor owns the process tree and saves an immutable
completion receipt. It can survive a restart of the workflow-server process.
A service-manager restart that kills the entire parent service control group
requires the existing private worker-unit launch mode; creating a separate
session with `setsid` alone does not protect a worker from that operation. If
the supervisor itself is lost, Herder reconciles the durable evidence and never
blindly repeats the command.

New native-enabled runs also persist the completion order of all built-in
workflow operations before allowing their JavaScript continuations to run.
Replay releases saved promises in that order. This keeps step identities stable
for nested `Promise.all` branches, including branches that combine `exec()` with
timers, MCP calls or AI operations. Legacy journals keep their original format
and behavior. Native execution does not invoke any of those other mechanisms
unless the workflow calls them explicitly.

A workflow continuation also has a durable claim before guest code starts. If
publication becomes visible but its directory sync fails, no continuation starts.
The existing owner-file lease and workflow tick reconcile that abandoned claim
and replay its saved journal after storage recovers. A claim held by a live owner
cannot be taken over. Poll completions retain their answer and message cursor in
the same snapshot, so this recovery does not repeat the completed operation.

On recovery, a completed receipt supplies the original result. A live worker is
observed. Only a provably unlaunched prepared execution can start. Once launch
has become uncertain, disappearance of a PID is insufficient evidence to repeat
the command. Herder returns `exec_reconcile_required` when it cannot establish
the result. This is not a universal exactly-once guarantee for external effects.

The absolute deadline is saved once. Restarting the server or reconnecting a
client does not extend it. `workflow_cancel` stops new process steps and asks
the existing worker to terminate its owned tree, escalating within its bounded
grace period. The workflow remains `cancelling` until termination is confirmed;
it does not report successful cancellation merely because a signal was sent.
An unconfirmed or unauthorized stop remains visible for reconciliation.
Once STOP has been authorized and durably accepted, the existing owner can
finish that exact cancellation even if its native policy generation changes.
This limited cleanup path verifies the original principal, instance, process
record and parameter identity; it grants neither new execution nor output
access. A lost supervisor is reconciled without restarting its command.
An empty process tree with an unknown exit outcome remains
`exec_reconcile_required`, even when it permits cancellation to finish.

The same cleanup runs when a workflow returns or throws while another native
operation is still active, including `Promise.race` and a rejected
`Promise.all`. Herder saves the intended result, keeps the workflow in
`cancelling` while it confirms process-tree termination, then publishes the
original completion or failure. That finalization intent survives restart. An
explicit `workflow_cancel` during this cleanup takes precedence and yields
`cancelled`.

`workflow_status` includes `run.executions`, with the execution ID, state,
start time, elapsed time, timeout and byte counters. Reading that compact
process status does not read process log files. The journal stores receipt
references, and loads bounded output only when the workflow replays a completed
`exec()` result. Process time and resource-slot waiting are separate from the
TypeScript guest's CPU budget.

## Named steps and explicit workflow resume

Inside a named step, use the scoped API, for example:

```typescript
const built = await step("build", async s => s.exec({
  argv: ["cargo", "build", "--locked"],
  cwd: args.worktree
}));
```

The scoped execution key and its completion order survive journal replay and a
Herder restart. `workflow_resume` with the same source retains every native
receipt, including spawn failures, timeouts and cancellations. It also retains
all recorded prerequisite results and handled errors: replaying a caught MCP
error could otherwise choose different step dependencies and allocate a fresh
native execution key. A same-source resume therefore observes the original
decisions, including a later recorded failure. An uncertain native receipt
returns `exec_reconcile_required`.

A script can opt a read or otherwise safe-to-repeat command into one
replacement attempt with `exec({ argv: [...], onCut: "repeat" })`. Herder
first checks the original receipt. A completed command is not repeated, and a
command with a still-visible supervisor or recorded process is not repeated.
If the supervisor was lost and the recorded processes are gone, Herder saves
the original attempt and prepares a replacement with a separate durable
execution key. Restarting again does not grant another attempt. This option
does not apply to ordinary command failures, timeouts or explicit STOP. If
cleanup cannot confirm an execution's outcome, a workflow finishing
automatically can fail with an error without reporting the process as stopped
or freeing its reserved process slot. Explicit STOP still waits for evidence
that the process has stopped.

For a run that has already admitted native work, changing the source with
`source: "latest"` or requesting `rerun` is refused with
`exec_idempotency_conflict`. Start a new run explicitly when a new execution is
intended. Legacy runs without native work retain the existing resume behavior.
The artifact and resume entry points check the same owner, instance and current
native policy as status and cancellation.

A stop of herder can cut an external call (MCP, deliver, callback, git or
Herder) before its reply became durable. The next start decides by the call
(`crates/herder/src/workflows/cut_call.rs`):

- a read of herder or git, a tick of the autopilot, and a call of herder with a
  `request_key` or `nonce` is asked again and the run goes on: the key makes the
  second call answer with the outcome of the first;
- any other call follows the script's own word in the last argument of `mcp`,
  `herder` and `callback`. `{ onCut: "repeat" }` is for a read. `{ onCut: "throw" }`
  is for a write: the call throws `workflow_call_cut`, and the script reads back
  whether it happened before it writes again;
- without a word the workflow stops rather than replaying that effect.

Resume without independent evidence returns
`workflow_resume_requires_reconciliation`. After the run is Failed and the
original call's successful result has been independently verified, an
authorized operator can use same-source resume with its saved
`metadata.external_reconciliation` binding:

```json
{
  "run_id": "<original-run-id>",
  "source": "same",
  "reconciliation": {
    "key": "<saved-call-key>",
    "revision": 1,
    "call_hash": "<saved-call-hash>",
    "value": "<independently-verified-success-result>",
    "evidence": "<reference-to-the-independent-confirmation>"
  }
}
```

This attests a result; it does not call the external tool again. The original
run, journal revision, completion order and all prior causal decisions are
retained. The attestation is durably audited with the caller principal. A
mismatched or missing binding, missing evidence, changed source, or explicit
rerun is rejected. This recovery path accepts verified success only; do not
supply an invented result for an ambiguous or unsuccessful effect. A legacy
record lacking exact call evidence remains blocked. Subsequent resumes of a
reconciled run cannot discard its recorded effects by changing source or
rerunning steps.

The existing `workflow_run` contract reuses a run when the workflow name,
original argument representation and original `limits.cpu_ms` are unchanged.
Retry the same request payload, including any `args.requestId`: do not convert
string-valued JSON arguments into an equivalent object, or change the CPU limit,
because either change can allocate a different run and execute native effects
again. For an intentionally new operation, include a new explicit request ID
in its arguments. Recovery of an uncertain existing operation must keep its
original run identity; do not generate a fresh request ID as an automatic error
fallback.
