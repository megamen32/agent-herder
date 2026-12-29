# Native Windows process port: invariant and staged acceptance

Baseline: public main 1fe64d21ddd6c81e02a452802d477f2d1362fd4b.
Windows is not currently a supported execution backend. This directory
contains a native process-identity prerequisite, not a claim that the
cabinet or its authority can currently run on Windows.

## Existing execution boundary

- process/mod.rs selects Linux or Darwin only. It delegates capture, observe,
  supervision, owned scope, descendants, signals, reaping, completion evidence,
  empty scope proof, boot changes and optional worker launch.
- process/types.rs persists node/boot/PID/kernel-birth and a tagged-by-shape
  LinuxCgroup or DarwinCoalition scope. Older receipts must remain readable.
- process/storage/store_launch.rs records admission before launch and uses
  Unix pre_exec/setsid on direct launch. Worker supervise.rs records the
  actual child after spawn, matches exact identities, reaps and signals.
- process/storage/store_query.rs and remote_deadline/watchdog.rs use real
  scope/boot evidence to resolve a lost supervisor, never just a PID list.
- native_spawn.rs uses UnixStream, FD passing, raw exit status; native_io.rs
  and storage/scratch also depend on Unix ownership/locking boundaries.
- application/scoped_stop.rs deliberately rejects other platforms at compile
  time. The authority must be ported with its invariants, not removed.

## Stage A: handle observation

identity.rs uses documented OpenProcess, GetProcessTimes, and
WaitForSingleObject on the same owned handle. No write/termination access.
PID zero, access denial, failed reads or waits are not successful absence.
Tests exercise a live current process, mismatched birth/PID, and the retained
handle of a disposable child after it exits. Run on a native Windows runner:

    rustc --edition 2024 --test crates/herder/src/process/windows/identity.rs -o identity-tests.exe
    .\identity-tests.exe

FILETIME is only the birth part of the durable identity. A kernel boot
generation or equally strong persisted identity contract must be validated
on minimum supported Windows; GetTickCount64 subtracted from a wall clock is
not such proof. Do not connect this module as a complete backend until then.
Reopening a missing/inaccessible process is not sufficient to certify an
execution or job absent.

## Stage B: supervised scope and crash proof

The independent `job.rs` primitive now exercises creation into an unnamed
Job Object using creation-time JOB_LIST with a suspended primary thread.
It confirms membership through the two retained native handles before
resume, verifies kill-on-close and no breakaway limits, never exports or
reopens a job handle, consumes one launch attempt and reads native accounting.
Tests exercise owned child and grandchild, a separate unaffected child,
breakaway rejection, kill-on-close, no second launch after success/failure,
ABI layout and UTF-16 argv quoting. This proves only the live handle primitive
when native tests pass. It does not authenticate persistent scope across
restarts, create a private named-job DACL, establish kernel boot generation,
or claim recovery if the launcher dies during CreateProcess.

    rustc --edition 2024 --test crates/herder/src/process/windows/job.rs -o job-tests.exe
    .\job-tests.exe

Target Windows 10/11 x64 first. Use native named Job Objects with no
breakaway. The owning supervisor must retain exact job handles and a
private unique name, reject an already-existing job rather than adopt it,
and use an owner-only security descriptor. Kernel job association at process
creation via STARTUPINFOEX / PROC_THREAD_ATTRIBUTE_JOB_LIST is required;
spawning a running process and subsequently assigning it is a race.
Avoid process-wide mutable working directories or environment variables.

Test ordinary descendants, grandchildren, attempted breakaway, rapid PID
reuse, worker restart before and after the launch marker, owner death,
concurrent cancel/status, and external process PID never terminated.
QueryInformationJobObject active-process membership is a source of proof
only while the original owned object is authenticated and valid; Toolhelp
process enumeration is merely advisory. Consider job kill-on-close and
separate lifetime owner to avoid orphan work, but do not infer completion
from a missing named handle or an undocumented interrupted CreateProcess
rollback guarantee. Persist a Windows scope variant with explicit format
and leave both existing Unix variants unchanged.

Native worker must report exact exit status and bounded stdout/stderr;
provide Windows handle/pipe semantics replacing UnixStream and raw wait
status without weakening durable deadlines or owner cancellation. Test
stop-grace/force termination on the job, not arbitrary taskkill /T of a PID.
No support claim until zero-live-member and no-replay proofs are tested.

Microsoft references:
- https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects
- https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-createjobobjectw
- https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-updateprocthreadattribute
- https://learn.microsoft.com/en-us/windows/desktop/api/processthreadsapi/nf-processthreadsapi-getprocesstimes

## Stage C: secure storage and owner authority

Use a Windows-specific native kernel-handle identity and DACL/owner SID
contract for state, gate, executable and directory checks; reject unexpected
reparse points and junctions. Preserve atomic publication and single ownership
when opening files, not a path pre-check followed by raceable reopening.
Use Windows sharing/locking equivalents and durable rename semantics.
Reject scope mismatches before effect, with concurrent/restart tests.
Do not add Windows paths to existing Unix mode/uid checks as exceptions.
Local authority owner bootstrap, scoped HumanStop, and HTTP gates must use
the same proven security contract.

## Stage D: release and one-command smoke

Use a Windows-native hosted check (target x86_64-pc-windows-msvc) once
per selected candidate, capture exact locked compiler diagnostics, not
duplicated full CI. The same verified build creates all required native
executables and Vite assets, with version/source/target manifest plus hash.
Use a PowerShell one-line installer, under a user-owned profile directory
with verified private DACL, atomic current pointer and no elevation;
no Rust/Node prerequisites. Never install an archive if its SHA, target,
version or release markers do not match. Release publication only after
the tested Windows native process, authority, real local bootstrap and
HTTP health plus UI smoke all pass. Preserve existing installs on every
failure and downgrade/rollback tests. No stable/dev Windows asset or
installer advertisement until this is true.

## Observed first full Windows check

Run 52426618821 (job 162175616126, source
261502b1b612c2e05f654cc0a8559ade19c56b92) passed the independent native
process identity tests, then failed the locked
`herder-http` cargo check in the `herder` library. Rust emitted 217
located diagnostics: 126 adapter, 44 application, 23 workflow, 11 RAG,
5 ownership, 4 CLI, 3 MCP and 1 common-error diagnostic.
Not 217 independent defects: 97 E0433, 67 E0425, 41 E0432,
6 E0599, 4 E0277, 2 E0531.

Primary dependency clusters:
- Scoped stop authority unavailable by platform gate: 32 direct missing
  imports/references of scoped_stop and related cascades. It contains the
  actual Unix identity/locking boundary; this remains blocked on a proven
  native equivalent. Extracting display-only excerpt removes unnecessary
  coupling without activating the authority.
- Process module is gated out in lib.rs, hiding its underlying portability
  errors: 10 direct missing imports/references. Identity and retained-job
  witnesses support future backend work but do not by themselves port
  native_spawn, worker, storage, crash evidence or deadline control.
- Windows lacks the Unix storage/locking API used across delivery_keys
  (15 diagnostics), RAG paths, ownership and coordination/channel_store.
  Direct compiler clusters include 25 missing std::os::unix,
  14 geteuid, 4 getegid, 8 O_NOFOLLOW, 4 O_NONBLOCK, 3 O_CLOEXEC,
  2 O_DIRECTORY, 2 flock and dependent lock/metadata APIs.
- Adapter lifecycle and browser/coordination modules hidden by Unix gates:
  ring_turn (8), sessions (6), channel_store (8), cause (5), and others.
  Preserve these gates when implementation depends on authority, secure
  storage, IPC or process ownership; the platform-neutral ring/cause and
  provider-failure projection can be exposed independently.
- Actual Unix process/IPC callers: kill (6), SIGKILL (4 including pattern),
  UnixStream (2), process_group, fd/fcntl, and platform-specific time/user
  APIs. Replace with exact native contracts, not success stubs.

A single later full check is useful after these grouped seams land;
independent native witnesses can be compiled without repeating the
unchanged 217-diagnostic gate. No release or installer is enabled here.

## Stage A2: versioned capture and observe

The telemetry_identity module extends the tested retained-handle birth
primitive with documented ProcessTelemetryIdInformation (class 64) via
dynamically resolved NtQueryInformationProcess. It validates returned prefix
size, PID and CreateTime against independent GetProcessTimes on that same
handle. Only the identity prefix is inspected, never the trailing
command-line/path/SID metadata. Missing or unsupported query capability
does not fall back to an uptime-derived or estimated boot time.

Field mapping to the existing ProcessIdentity is exact: node_ref is the
authenticated local store node, boot_id is canonical
windows-telemetry-v1:<kernel BootId>, pid is exact, start_ticks is native
ProcessStartKey. Windows observations require the independently supplied
local node_ref, reject foreign nodes and unsupported token versions,
and treat query/open failures as Unknown. A proven higher BootId on the
same node establishes earlier boot gone; a lower counter is Unknown
(OS restore/reinstallation not trusted). On the same boot, the identity
of the retained handle must match before a living/exited observation:
a different kernel start key proves PID reuse. Missing/reopened PID by
itself is never a successful absence. No termination API is exported.

The existing native identity test runner compiles the new nested module;
it adds tests for native repeated capture, exact same-handle observation,
versioned fields, foreign node and boot/query failures, and malformed
binary telemetry prefixes. Keep job/authority/scope gates disabled until
the remaining stages are verified. No changes to the existing serde
ProcessIdentity struct or Linux/Darwin receipt decoding. A future adapter
maps these fields one-for-one and must supply the actual local store node,
never copy the expected receipt's node as authorization.

Class 64 and structure are documented, but NtQueryInformationProcess is
version-sensitive and Microsoft recommends dynamic resolution. Minimum
native support must be established by the runner, not assumed:
https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntqueryinformationprocess
https://learn.microsoft.com/en-us/windows/win32/devnotes/process_telemetry_id_information_type
https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntddk/nf-ntddk-psgetprocessstartkey

## Stage A3: actual shared identity API

The original serde ProcessIdentity and ProcessObservation definitions moved
byte-for-byte into platform-neutral process_identity.rs. Unix process/types.rs
re-exports them, keeping the old import and serialization paths. Linux/Mac
capture and legacy observation implementations are untouched; an additive
node-scoped observe_process_for_node delegates after matching the independent
local node. Windows crate::process exposes only actual same-type read-only
capture_process / observe_process_for_node (no node-less overload), plus
resource reads of a known local ProcessIdentity.

Windows uses the exact retained process handle to sample instantaneous
working set and private commit via K32GetProcessMemoryInfo, and cumulative
user/kernel CPU in 100 ns units via GetProcessTimes. Read-only limited-query
rights only; no process listing, arbitrary PID resource access or memory
read permission. The native identity is verified before sampling; birth and
liveness are rechecked on that handle before returning any counters.
These are per-process observations, never a proof of owned-tree emptiness.
https://learn.microsoft.com/en-us/windows/win32/api/psapi/nf-psapi-getprocessmemoryinfo

A small Windows-only Cargo witness compiles the production process_identity.rs
directly and tests original serde serialization, exact actual Windows
capture/observe mapping and resource sampling. Its source-pinned lock is the
existing serde dependency closure and is to be validated by native Cargo:
    cargo test --locked --manifest-path tests/native/windows-process-identity-contract/Cargo.toml

No scoped-stop, worker, storage, execution, job termination or authority
backend is activated for Windows by this change.

## Stage B2: synthetic owned stdio launch proof

The already-proven creation-time Job Object now has a focused test-only
fixture that combines two STARTUPINFOEX attributes: JOB_LIST and
HANDLE_LIST. Exactly three intended child handles are made temporarily
inheritable; the parent endpoints remain non-inheritable. The parent
clears and verifies those temporary flags immediately after CreateProcessW
and before the same suspended-launch membership/image/resume boundary.
There is no general production child-launch constructor in this fixture.

Each pipe is a new random local named-pipe endpoint, first-instance only,
remote clients rejected. The same shared current-token owner SID and
owner-only DACL builder used by private filesystem creation is reused.
GetSecurityInfo (SE_KERNEL_OBJECT) reads back the exact connected pipe
handles, verifies current owner, protected single owner ACE, and rejects
additional principals. The client must be the creating process before
passing its handle to the child. No ACL or permission mutation is used.

The chosen fixture executable is only current_exe; the cwd is a fresh
owner-private local fixture directory. Both canonical native paths are
pinned with non-reparse handles that deny write/delete sharing; the exact
native image path is checked on the suspended child handle before resume.
The environment is an explicit Unicode block containing only the tested
SystemRoot and fixture cwd/probe, not inherited PATH, CODEX_HOME or tokens.
The child itself verifies actual cwd/environment and exact incoming bytes,
then emits distinct stdout and stderr markers. Parent stdin goes through
the same proven bounded Windows overlapped writer. Job emptiness and
closed parent copies precede the fixed small fixture-only output reads.

Run on the selected Windows native runner, serially to exclude unrelated
spawn races during temporary handle inheritance:
    cargo test --locked --manifest-path tests/native/windows-process-identity-contract/Cargo.toml --features owned-stdio-proof --test owned_stdio stdio::actual_owned_child_bidirectional_stdio_with_private_explicit_handles -- --test-threads=1

The opt-in test target includes actual existing shared private filesystem
source and the existing native pipe writer, no new dependencies. The
ordinary standalone Job Object tests are unchanged unless this proof
feature is enabled. Required before real owner use: durable named job
identity/launch-crash admission, production pinned ancestor/executable
authorization, process-wide launch synchronization (not just one test
thread), bounded stdout/stderr readers, explicit authority-defined env/cwd
and restart/stop proofs. No Windows native Codex owner capability is
enabled here.
