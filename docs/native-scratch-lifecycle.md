# Opt-in native local scratch lifecycle

This candidate adds one cooperative storage contract to the existing
`process_completion` **local `start`** path. It does not enroll existing jobs,
remote starts, attached processes, or model turns. Production configuration is
unchanged. Native acceptance must pin the current core and companion worker from
the same source revision before enabling a private test profile.

## Installed authority and request

The trusted `ProcessRuntimeConfig` can optionally contain `scratch_policy`.
It is a version-1 `ScratchPolicy` with:

| Field | Meaning |
| --- | --- |
| `policy_ref` | Installed policy name selected by an authorized local request |
| `execution_store` | Exact canonical path, device and inode of this `ExecutionStore` |
| `scratch_root` | Exact canonical path, device and inode of the registered `.tmp/expiring` root |
| `minimum_available_bytes` | Explicit operating floor for this installation |
| `max_task_bytes` | Largest accepted declared peak |
| `max_reserved_bytes` | Aggregate outstanding peak limit for this store |
| `retention_hours` | Retention after completed results; normally 24 |
| `marker_program`, `marker_sha256` | Existing installed marker finalizer and verified digest |

Store and scratch roots must be on the same filesystem and disjoint. They must
be owned, canonical and not group/world writable. Replaced roots, symlink
aliases, another store, or a different installed policy fail closed. Enrollment
is immutable in `scratch-policy.json` in the same store. Only this one enrolled
store coordinates its producers. Multiple independent profiles/stores do not
automatically share a global disk budget.

An authenticated, authorized `automation_create` request (retired from the
tool list; it answers until 2027-04-05) retains its existing
resource-binding authorization and adds only:

```json
{
  "mode": "start",
  "argv": ["/usr/bin/bash", "/owned/worktree/deploy/scripts/cargo-scratch-gate.sh",
           "/owned/worktree/crates/herder/Cargo.toml", "check-bins"],
  "cwd": "/owned/worktree",
  "deadline_unix_ms": 1799999999000,
  "stop_grace_ms": 2000,
  "scratch": {"policy_ref": "owned-native-gate", "peak_bytes": 34359738368}
}
```

The deadline and byte values above are examples, not production defaults. In
particular, the earlier 300 GiB free-space operating target is not an admission
floor. A real production floor requires measured live demand. A request cannot
choose a scratch root or cleanup command. Absent `scratch` remains byte-for-byte
compatible with the old persisted payload/hash input. Older companions reject
the unknown request field rather than silently accepting unenforced scratch.

## Admission, ownership and pressure

Before a payload starts, the actual native worker takes the existing store lock,
enumerates immutable per-execution `scratch.json` allocations, and observes
filesystem availability with `statvfs`. It admits a job only when its requested
peak fits both the installed aggregate limit and:

`available >= minimum_available + outstanding_full_peaks + requested_peak`.

The **entire peak** stays reserved through starting, running and unknown states.
Written bytes are deliberately not credited to another running job in this first
version. This is conservative and may reject work despite sufficient physical
space. A receipt published during an admission snapshot keeps the reservation
for that observation instead of being mistaken for corruption. There is no
reservation TTL or automatic capacity queue.

`StorageDenied` is a definite no-payload-start outcome. The same request key
still refers to that immutable rejected execution; a later authorized attempt
uses a new key after capacity/policy is addressed. `StoragePressure` means the
free-space floor or pinned directory identity failed while running; the original
worker stops only its owned tree using the existing stop protocol. Availability
is sampled at most once per second, without recursively measuring scratch.

The worker creates a private directory directly under the enrolled root, holds
`.cleanup.lock`, and publishes its immutable allocation before spawning. The
payload receives `HERDER_SCRATCH_DIR`. The named Cargo gate places both
`CARGO_TARGET_DIR` and `CARGO_BUILD_BUILD_DIR`, plus `TMPDIR`, inside that exact
directory. It accepts only `check-bins` or `scratch-policy-tests`; it does not
forward arbitrary Cargo output/config overrides. It does not install a CPU/RAM
quota or generic job limit. This task's build invocation may explicitly choose
jobs=4 according to repository guidance.

This is placement, conservative admission and free-space monitoring, **not a
filesystem sandbox or hard per-task quota**. It does not prevent an authorized
arbitrary command or build script from writing elsewhere, and does not control
external writers. Source worktrees are borrowed and never garbage-collected by
this path. The shared Cargo registry remains a separately retained cache. The
first enrolled producer is the explicit deterministic gate, not a model `ask()`
whose lifetime could end before a remote build.

## Durable result and cleanup handoff

The original worker must prove the whole tree stopped. A root PID exit, elapsed
time, vanished observer, or helper exit is insufficient. Stdout/stderr are
synchronized under `ExecutionStore`, outside scratch, before the immutable
completion receipt. Only that exact receipt releases the peak reservation;
existing physical scratch is still charged by filesystem free space.

Both worker finalization and controller recovery compose resource bindings with
the same scratch hook. After exact whole-tree proof, the hook drops its own
scratch lock, persists `scratch-cleanup.json` as `pending`, and records an exact
marker-attempt intent before invoking the existing marker CLI. The marker owner
includes the completion receipt hash. A stale/pre-existing marker without that
attempt is rejected. A lost acknowledgement adopts only the same matching
attempt/receipt/deadline and never rewrites an existing marker or extends it.
The scratch directory is fsynced before publishing `marked`.

Marker failure leaves durable pending state. Reconciliation retries only the
finalizer, never the payload. Unknown writer lifetime retains unmarked scratch
and its full peak. Crash between directory creation and allocation persistence
can leave a small unmarked directory; it is not automatically adopted or erased.
If the marked directory is already removed, finalization is idempotent and never
adopts a replacement with a different inode.

The existing marker collector still owns deletion after retention. It must
already be registered for the exact root; a private test root can prove marker
handoff but does not imply automatic collection. The server100 collector is
registered for `/home/roomhacker/ServersAdministartion/.tmp/expiring`.

Existing execution/automation status includes optional `scratch` metadata:
policy, declared peak, owned path, cleanup state/pending flag and reason. Missing
or unreadable evidence is reported as uncertainty and never authorizes cleanup.
Retained receipts/logs and source are outside this scratch cleanup contract.

## Acceptance boundary

Pure rules cover capacity boundaries, overflow, terminal proof, receipt races,
marker provenance/retention, status uncertainty and absent-field compatibility.
Native fixtures cover competing workers, a live child after root exit,
interrupted/unknown execution without replay, finalizer failure/lost ACK, stale
markers, and pinned store/root mismatch.

Before any production rollout, run an actual named deterministic Cargo gate
through the authenticated public local-start route in an independently owned
dev profile. Retain the exact source/core/worker hashes, request, stdout/stderr,
whole-tree receipt, allocation, marker and final status. The tests do not by
themselves establish coverage of all server100 writers.

## Placement and native temporary paths

Enroll a short canonical SSD root outside every Git repository. The legacy
ServersAdministartion scratch tree is inside its repository and is unsuitable
for generic test TMPDIRs: Git can find that ancestor, and long paths can exceed
Unix-domain socket limits. Existing active directories stay where they are.

New allocations use `exec-` plus 24 digest hex digits. Full execution identity,
policy hash, device and inode remain in immutable `scratch.json`; a directory
collision fails admission before any payload and never adopts or empties that
path. Existing full-name allocations remain readable without moving them.

For the reviewed `/srv/agent-scratch/.tmp/expiring` root, allocation `tmp` is
66 bytes and the existing native socket fixture suffix produces a 102-byte
pathname. Installation acceptance must actually bind that socket and verify
Git cannot find an ancestor at the exact configured root. This is a tested
placement envelope, not a promise that arbitrary deeper paths fit all APIs.
Collector coverage is a separate installed-root requirement; a valid marker
alone does not prove a timer will collect a newly enrolled root.
