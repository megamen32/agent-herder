# Native Windows cabinet: port and release contract

Source inventory: public main `1fe64d21ddd6c81e02a452802d477f2d1362fd4b`.
This is a blocked native port, not a released Windows target. No Windows compiler
or live cabinet was run for this inventory. Linux and Mac support remain unchanged.
The process/Job Object implementation is independent work; this lane owns the
HTTP composition, private storage, IPC, bootstrap and release gates.

## What must actually change

| Boundary | Current source and behavior | Windows acceptance gate |
| --- | --- | --- |
| HTTP executable | `crates/herder-http/src/main.rs:77-79` returns "trusted owner profiles require Linux or macOS"; run and serve_http also Linux/macOS-only; depends on herder | Native owner profile and runtime available, no success-only unsupported executable; actual loopback HTTP health and authenticated owner tool round trip |
| Private profile and token | `main.rs::write_token_file` uses exclusive create with mode 0600; `adapter_profile.rs::serve` rejects shared profile/state and creates private profile-access.json | Share a checked private-storage interface with native owner bootstrap. Create with protected DACL, not create-then-fix; validate owner SID, effective access, handle identity and non-reparse ancestry; reject unsafe existing paths before parsing or writing |
| Credentials | `oauth/service.rs::begin_write/save` stable sidecar lock, mode 0600 on Unix; `oauth/types.rs::StoreVersion::read` inode/ctime on Unix, only modified/length elsewhere; `oauth/flows.rs::check_legacy_registration` Unix-only checks | Explicit Windows owner ACL and regular-file validation on all reads, lock and atomic replacement. Cache identity uses opened file identity or re-read each time, never timestamp/length alone. Tests for same-size token replacement, concurrency, corrupted file, foreign owner, link/junction and failed replacement |
| Attachments | `panel/attachments/store.rs::save/write_new` creates private dir 0700 / files 0600; bounded identity/scoped reads and collision checks | Same checked directory/handle access; preserve attachment limits and scope, and reject reparse traversal and foreign writers. Replace permission-bit assertion in actual private-mode roundtrip test with equivalent native ACL assertion, not no-op |
| Authenticated IPC | `authority_channel.rs::from_authenticated_stream` takes an already authenticated exclusive UnixStream; serialized exchange invalidates channel on malformed/oversize frame, cancellation or timeout. Mesh, mailbox and other modules are cfg(unix) in lib.rs/main.rs | Generalize frame exchange to authenticated AsyncRead/AsyncWrite while keeping the trusted constructor private. Native local named pipe with owner DACL, reject remote clients, verify expected peer SID/process identity. Do not equate any localhost socket with owner. Preserve all exchange tests and add impersonation/foreign peer tests; separately port Mesh/mailbox/lease/waker or do not register those capabilities on Windows |
| Graceful stop | `production.rs::shutdown` uses Tokio Unix SIGTERM and Ctrl-C, stops callback scans. main drops runtime before releasing ownership; serve_http closes watchers/drains before finishing | Native foreground console stop and authenticated service stop if later supported; preserve cancellation, drain and lease order. Test in-flight query, watch close, bounded cancellation, unrelated processes left alive. No generic kill by basename |
| Dependencies | `herder-http/Cargo.toml` unconditional rustix(fs,net), rusqlite inherited bundled feature from herder; `herder-compat` depends on herder | Move platform dependencies under target cfg only after replacing actual uses; test locked MSVC link and SQLite. A platform cfg hiding errors without verified replacement is not a port. Continue to run Linux/macOS tests |

## Bootstrap and one-command Windows installation

`scripts/start-local.py` currently imports fcntl, compares st_uid/mode along
ancestors, creates mode 0700 and O_NOFOLLOW lock, calls flock/geteuid, and
expects the symlink current to resolve to a direct child in releases. It
constructs an isolated HOME, TMPDIR, CODEX_HOME, keeps stable authority identity,
and waits for exact ready health. Simply replacing these with Path.mkdir or
using a broad inherited Windows ACL would lose owner isolation.

Native first-run should be a compiled user-level bootstrap executable next to
herder-http.exe: resolve the current user's local application data using the
known-folder API (not a caller-controlled environment variable), create a private
program and state directory with explicit SID ACL, lock with an OS file handle,
and use the same validated profile schema and authority enrollment as native
Linux/Mac. An elevated token must not silently change the intended owner.
Preserve existing validated owner state; refuse a foreign owner, reparse/junction,
or wrong profile instead of repairing it silently. Prefer a version pointer
file atomically replaced in the same private directory over junction/symlink
privilege requirements. Validate pointer target is a direct installed child.
Set process environment explicitly, preserve provider-login state, provide
loopback-only cabinet readiness and authenticated owner profile, and keep native
graceful Ctrl-C cleanup. No service install/admin requirement and no auto-start
of foreign process.

One documented command should download the release's Windows-specific
`install.ps1` and execute it explicitly. It can select stable/dev channel, check
Windows x64, download a matching source-qualified ZIP plus hash from the same
trusted release, validate file list/root (reject absolute paths, traversal,
links/reparse, duplicate aliases including case collisions, device names,
alternate data streams), install into a private staging directory, verify
VERSION/SOURCE_SHA and PE architecture, atomically select the complete version,
and optionally start the native bootstrap. Rollback switches to a verified
prior complete version; it never terminates an already running instance.
A failed/missing archive or hash leaves the previous version untouched. Do not
suggest bypassing execution policy or disabling Defender. No script is shipped
until these gates pass on Windows itself.

## Hosted checks and artifact gate (same build, not a duplicate OS matrix)

1. Native first proof in isolated manual Windows x64 hosted runner with locked
   repo toolchain. Initial exact target commands:
   `cargo check --locked --target x86_64-pc-windows-msvc --manifest-path crates/herder/Cargo.toml --all-targets`
   and analogous herder-http, herder-compat, herder-rollout. Compile/link failures
   are recorded as real blockers, not skipped green. Existing workflow's release
   list in fleet-session.yml includes herder-http, herder_native_stdio,
   herder_process_worker, herder_state_migrate, herder_zcode_ahap,
   herder-rollout, ahap-owner-bootstrap. Each must be linked/executed or the
   supported Windows scope explicitly narrowed before claiming parity. Other
   crate tools (load-watch/leak-watch) are separate native targets; do not
   silently include unsupported binaries.
2. Run native Windows storage/SID and process/IPC synthetic adversarial tests
   before enabling the HTTP composition. Existing tests to port, not discard:
   `herder-http/tests/authority_channel.rs` four protocol tests,
   `panel::attachments::store::tests`, `ui_api_routes`,
   `tests/native/test_install_local.py::test_install_start_health_and_preserve_profile`.
   Add explicit Windows real fixture tests for SID access, malformed profile,
   non-owner read/write, reparse path, pointer and ACL races, same-stat replacement,
   valid/foreign pipe, Ctrl-C during pending request, and stable owner state
   after install/upgrade/rollback. Fake healthy endpoint alone is insufficient:
   run actual cabinet and actual scoped owner fixture request.
3. Build the needed release .exe files and Vite static web once in that same
   native runner, test the exact packaged ZIP installed in a fresh disposable
   user directory and upgraded from the previous verified version, check PE
   architecture and exact SOURCE_SHA/VERSION/hash. Reuse its successful internal
   artifact for release promotion with the same trusted run/same-repository
   restrictions as the macOS channel. Never publish from PR; no Windows ZIP
   until actual native compile, smoke and archive/install gates pass.
4. Integration with the platform selector after the first real native gate:
   ordinary changes stay Linux; Windows-specific/shared Windows-sensitive paths,
   intentional full-ci, release tags, manual and scheduled checks select Windows.
   Common storage, process or ownership contract change must select affected
   OS tests. No new required or default broad Windows job before actual evidence;
   existing required Browser check remains intact.

Current blockers are native process/ownership, private-storage and IPC
implementation. They must be removed before broadening cfg or enabling the
Windows release channel. A Linux cross-check by itself cannot establish Windows
DACL or console/pipe behavior; WSL is not native Windows acceptance.

### First checked leaf primitive

`crates/herder-http/src/windows_private_leaf.rs` is standalone Windows source,
not wired into HTTP/bootstrap yet. It opens an existing fixed ASCII leaf under
a *preverified* parent with no-follow-final and read-only sharing, checks the
opened disk object's attributes, obtains the process TokenUser SID and actual
handle security descriptor, and accepts only a protected explicit DACL with
plain non-inherited allow ACEs for that owner/SYSTEM. It never grants permissions
or repairs an existing file. The same returned handle is the checked object.
This deliberately rejects otherwise legitimate complex ACLs until supported
and proved. It does not resolve ancestor/junction races, secure creation,
atomic replacement or privileged pre-existing handles. No production trust
boundary has been switched.

Native witness command on the next approved Windows portability candidate:
`rustc --edition 2024 --test crates/herder-http/src/windows_private_leaf.rs -o <temp.exe>`,
then run the executable. Synthetic ACL fixtures reject foreign, inherited,
malformed and complex ACEs and stream/device-like names. One Windows-only test
creates a uniquely named *empty* disposable file with an owner-only explicit
DACL at creation, checks the actual file handle, and removes only that fixture.
It does not change an existing user file, profile or directory ACL.
No native execution was available at authoring time.

Primary API contracts:
- [CreateFileW flags and access/sharing](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew)
- [GetSecurityInfo handle descriptor and LocalFree ownership](https://learn.microsoft.com/en-us/windows/win32/api/aclapi/nf-aclapi-getsecurityinfo)
- [GetTokenInformation TokenUser](https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-gettokeninformation)
- [Security descriptor control](https://learn.microsoft.com/en-us/windows/win32/secauthz/security-descriptor-control)
- [ACCESS_ALLOWED_ACE layout](https://learn.microsoft.com/en-us/windows/desktop/api/Winnt/ns-winnt-access_allowed_ace)

### Observed first full native gate

The first dedicated Windows runner on source
`261502b1b612c2e05f654cc0a8559ade19c56b92`, Actions run
[52426618821](https://github.com/megamen32/agent-herder/actions/runs/52426618821),
successfully executed the standalone Win32 process identity witness tests,
then failed the real locked HTTP compile with 217 compiler errors. This is
the current full-port RED, not a runner failure or successful Windows build.
The standalone private-leaf and Job Object prerequisites are tested on the
same intentional branch on later pushes; they are not yet wired into the
cabinet, so repeating the known full compile for each isolated prerequisite
adds no evidence. The full compile remains a strict gate on intentional changes to actual core
source or an explicit manual run. Isolated witness-only changes do not repeat
it. No release or publish is enabled and the existing full compile failure
is not waived.

### Shared handle-relative private filesystem prerequisite

The prior leaf validator now lives once in
`crates/herder/src/windows_private_fs.rs`; the old HTTP proof entry is a thin
module path reference, so the existing standalone rustc witness continues to
exercise the same implementation. The future shared API is:
- `PrivateDir::from_preverified_anchor(File)`: verifies the already pinned
  intended directory, protected owner/SYSTEM-only DACL and native identity.
  It cannot establish the meaning of an arbitrary anchor path; bootstrap
  still must supply that trusted root without following a wrong ancestor.
- `open_dir(&self, &OsStr)` / `open_file(&self, &OsStr, PrivateFilePolicy)`:
  one fixed ASCII leaf per native root-handle-relative open. Open type-neutrally
  with FILE_OPEN_REPARSE_POINT, validate directory/file and reparse attribute
  on that same returned handle, require the same volume and owner. No path
  reconstruction or fallback. Repeated verified directory handles give
  traversal from the established anchor. A regular leaf must have one link.
- `PrivateFile { file, identity }`: returns the exact read-only checked
  file handle and volume serial + 128-bit file ID + link count. The caller
  must not reopen by path or treat these fields as a Unix uid/dev/ino mapping.
- `OwnerReadOnly` additionally rejects owner ACEs with rights outside
  FILE_GENERIC_READ; implicit owner ability to change DACL and privileged
  SYSTEM remain. No claim that ACL proves immutable contents.

There is no write, no create, no atomic publish, no directory fsync equivalence,
and no existing runtime activation. A separate write-handle/secure creation and
durable no-replace publication contract must be designed and actually tested;
do not infer it from this read-only primitive. Initial root anchor provenance
and reparse-race handling before the anchor remain bootstrap blockers.
The new native nested fixture checks two exact same-file identities, wrong
object type, parent traversal, read-only policy and rejection of hardlink aliases.
Actual junction negative witness, native compiler and test results are still
needed before this can authorize production reads. Existing Unix behavior is
unchanged.

Additional primary API contracts:
- [NtCreateFile user-mode root-directory-relative open](https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntcreatefile)
- [OBJECT_ATTRIBUTES root directory](https://learn.microsoft.com/en-us/windows/win32/api/ntdef/ns-ntdef-_object_attributes)
- [GetFileInformationByHandleEx](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getfileinformationbyhandleex)
- [File ID and volume identity](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_id_info)
- [File standard info including links and directory type](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_standard_info)

The next exact native run
[52427551642](https://github.com/megamen32/agent-herder/actions/runs/52427551642)
at `55d1cb528329a55fa3b112a705f2354c5ccbf79a` passed the original three
standalone identity, private leaf and Job Object witness steps. That does not
change the full-cabinet RED. The shared relative directory/file primitive
extends the original leaf step in the same runner. The next aggregate also
adds separate witness steps for the portable delivery lock, native no-replace
publication, native file snapshot, pure display excerpt and Win32 throttle marker. Browser/RAG
authority gates are compiled/tested with the future whole-crate port, not
claimed proven by these isolated witnesses. No release artifact is produced.

### Existing current-user root acquisition

The shared read-only primitive now has a candidate
`PrivateDir::open_existing_profile_root(&[&OsStr])`. It obtains the path from
GetUserProfileDirectoryW on the same process token whose exact TokenUser SID
is verified, not environment variables or an arbitrary absolute override.
Only a local fixed drive and normal components are supported; a normalized
volume GUID root check refuses a SUBST to a subdirectory. Prefix and profile
components are opened relative to the preceding handle with no-follow-final
and same-volume/type checks. Prefix ACLs permit ordinary read/traverse and
create rights but not untrusted delete-child, write-attributes or security
mutation; owner is restricted to current SID/System/Admin for the system
prefix, and exact current SID for the profile and user-level intermediate
directories. Final selected application root still requires a protected
owner/SYSTEM-only DACL. Inherit-only ACEs do not apply to the current object;
each next component is separately checked. Complex ACLs fail closed.

This deliberately refuses unsupported profile layouts and ACLs. No fallback
to a caller-supplied path, no elevation, no permission repair or root creation.
The already existing anchor is read-only. Protected creation, write/lock,
atomic publication and durability still require their own checked primitives.
Native tests have not run yet; the new tests cover synthetic OS-path and
foreign-owner/write ACE negatives and an actual temporary NTFS junction
inside the native nested fixture. No real user profile is modified.

Primary additional API contracts:
- [GetUserProfileDirectoryW token-bound profile](https://learn.microsoft.com/en-us/windows/win32/api/userenv/nf-userenv-getuserprofiledirectoryw)
- [GetDriveTypeW fixed local volume](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getdrivetypew)
- [GetFinalPathNameByHandleW normalized volume root](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getfinalpathnamebyhandlew)
- [Windows file and directory rights](https://learn.microsoft.com/en-us/windows/win32/fileio/file-access-rights-constants)

### Guarded private store creation and publication prerequisite

The candidate shared module `windows_private_fs/write.rs` adds
`PrivateDir::try_lock_store(lock_leaf)`, requiring the same verified root
identity, owner SID and protected DACL before any operation. The stable lock
file is opened or created relative to the retained root handle. New objects
receive exact owner-only protected DACL at creation; existing objects must
pass the same descriptor and single-link checks before any data access.
The verified sidecar uses native exclusive nonblocking LockFileEx via
File::try_lock, permits competing opens but not delete sharing, and is never
removed on unlock. Each guarded store must use one stable lock identity.

The guard supports append without truncation (exclusive checked handle,
seek EOF, write, sync) and exclusive staging plus same-root native handle-based
FILE_RENAME_INFORMATION no-replace publication (sync staged contents, rename,
reopen through verified root and verify native file identity). Existing
targets, reparse and invalid alias names are not replaced. A successful
rename with missing/incorrect counter-read is explicitly returned as
RenamedReadbackUnavailable with expected identity, never retried automatically.
An interrupted append may have written a prefix; the application must own
record boundaries and use its stable receipt identity to reconcile. No
replace-existing operation or directory-fsync/power-loss guarantee is
claimed. A failed stage may remain for explicit recovery; no automatic
deletion, broad ACL grants or security repair.

Native standalone witness now includes two additional tests for exact stable
lock identity, contention and release; private file creation/reopen/append;
same-file native rename readback and target collision; and actual NTFS junction
append/rename rejection. Only unique disposable test roots are created.
These native tests are not yet executed and no production caller is wired.

Primary additional API contracts:
- [NtCreateFile access/share and create dispositions](https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntcreatefile)
- [FILE_RENAME_INFO no-replace and relative root](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_rename_info)
- [SetFileInformationByHandle](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-setfileinformationbyhandle)


The next aggregate run [52429145094](https://github.com/megamen32/agent-herder/actions/runs/52429145094)
at `bc934c33c2bd4f5dd3ea57854d4d611a6e838694` passed **all nine** standalone
and exact production process-contract witness steps, including the shared root
relative directory/file and temporary NTFS junction tests. The production
HTTP compile still failed with 97 errors, down from 217. No Windows cabinet or
installable Windows archive exists; native mutation remains disabled.
The next source batch adds guarded write tests to that same shared witness
and resolves grouped real CLI/MCP, application, adapter errors without
fabricating unavailable authority. Exact next compiler result is required.


Run [52432070739](https://github.com/megamen32/agent-herder/actions/runs/52432070739)
at `55560ae85a6ce986e89cef04d91886fba6e05599` passed the installer synthetic
contract and actual retained private owned-job stdio witness. The shared
filesystem witness compiled and ran 12 tests: 10 passed, two failed with the
same WinError 87 on the first no-replace rename, after stable lock/append and
strict directory ACL checks. The production HTTP compile failed with **65**
errors (from 71, 97, 217 on earlier exact runs).
The next source correction uses the documented native same-directory
NtSetInformationFile FileRenameInformation form on the already verified
retained staging handle (no DELETE sharing), with NULL RootDirectory and a
buffer sized at least sizeof structure plus counted UTF-16 name bytes.
It does not replace existing targets, rebuild paths, relax ACLs or bypass
same-ID counter-read. Both actual failing native fixtures are preserved;
the next Windows result is needed before claiming write publication works.

- [Native FILE_RENAME_INFORMATION same-directory form and sizing](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information)
- [NtSetInformationFile native operation](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntsetinformationfile)
