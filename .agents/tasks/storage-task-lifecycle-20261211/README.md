# Storage task lifecycle, server100

Status: private native cycle accepted and closed; current HTTP deployment integration remains active. Owner: lifecycle_design_review_dec11.

- Worktree: /home/roomhacker/worktrees/agent-herder/storage-task-lifecycle-20261211
- Branch: feat/storage-task-lifecycle-20261211
- Original main base: bd4093c1b68eb8a40fcbb12291088927e407adfb
- Retained build logs, receipts, private stand records and runtime copies: /home/roomhacker/herder-artifacts/storage-task-lifecycle-20261211
- Bootstrap scratch: /home/roomhacker/ServersAdministartion/.tmp/expiring/storage-task-lifecycle-bootstrap-20261211
- The bootstrap holds its producer lock while writing, selects both Cargo directories on SSD, declares 32 GiB peak, and stops its own build group below the explicit 64 GiB test floor. Jobs=4 is an invocation choice, not a generic runtime CPU quota.
- Private test state: /home/roomhacker/.cache/hsl-tests-20261211. Short temporary paths are outside Git. Existing active directories were not moved when the new shared placement policy was installed.
- New native scratch root: /srv/agent-scratch/.tmp/expiring, device 66307 / inode 2764217. The existing marker collector has separately accepted coverage.

## Evidence and remaining work

Frozen 89e25fa1 passed scratch pure/native gates, targeted recovery tests and clippy. The first private stand exited before authority creation because sysfs showed the host mount's interface inventory; it is closed. The corrected stand proved loopback-only isolation, authenticated configured resource access, genuine blank native thread creation and registration. Its first process request was definitely refused with effect:none because native Codex owner composition omitted existing process control dispatch. That attempt is closed, with no execution/payload started.

The focused regression captured four failures against the old routing and preserved canonical wait/error behavior. The native owner composition fix connects existing process get/pause/reconcile and merges list/wait-status evidence, preserving authenticated identity and authority. Exact red/green receipts: logs/bootstrap-08-redb.json and logs/bootstrap-09-green.json under the retained artifact root. The new 0e9ddc68 pair passed the six focused routing tests, clippy, check-bins and exact paired builds. Retained receipt: logs/bootstrap-10-native-dispatch.json.


## Accepted private native cycle

Source `0e9ddc68c9ee00fabb7c1e65b70cf3ec7eccbfbf`; no production enrollment is inferred.
Attempt 04 used the supported authenticated public `wait_register` route, genuine native Named/session registration, process get/list/wait-status/pause and reconcile. Its deterministic Cargo check-bins completed with exit0 in 64 seconds. Both Cargo output directories and TMPDIR were inside the owned SSD allocation; a real 102-byte Unix socket bind and negative Git-ancestor probe passed.

The original worker retained a whole-tree subreaper receipt with no descendant failure or possible surviving process. Scratch became marked only after completion, finalization acknowledged, and worker lock released. Repeated reconcile preserved the receipt and marker. All five retained output/metadata hashes were rechecked after the original unit/cgroup and PIDs were gone.

- Retained acceptance: `native-0e9ddc68/attempt04/evidence/acceptance.json`, SHA256 `9e64142aa9758bf91fa0d8c3bda92260b19a951d636d896da419be2e5d8dfd99`.
- Manifest: `native-0e9ddc68/attempt04/manifest.json`, SHA256 `1e4b0f38d00db29757ccb17340477943174c2322fbb1dddc32b472f378cc6287`.
- Closure: `native-0e9ddc68/attempt04/evidence/unit-closed.json`, SHA256 `10cea2a39cdea42dabea28782ac3c53406a090ef6649d03b1f2800399290d2c7`.
- Original completion receipt SHA256 `4349495f7ff6e29eacadf2503de6c5ae66ac79b16343fc8497296bb6b1febfde`; marker `ed37f83c2736c29a40d45331e5b20b99f208e70de8d018162d4cac729936f592`.
- Declared envelope: 8 GiB. Terminal allocated bytes: 675815424, not an exhaustive peak measurement or hard quota. Retention expires 2026-12-12 12:25:15 Europe/Moscow; this is cleanup handoff, not reclaimed bytes.
- A competing one-byte request was StorageDenied before payload start, because the first task retained its full declared peak.
- Six exact read-only `scope_unavailable/effect:none` refusals were preserved and recovered within the existing deadline. No mutation or unknown transport result was retried. Private denial continuation was admitted; external network was unreachable. There is no claim of zero internal continuation attempts.

Attempt 03 had already proved public routing and started Cargo, then its first harness version aborted on a definite read refusal. Its exact cgroup/PIDs are closed, but the original native record has no completion receipt. Its 166117376-byte derived allocation remains explicitly interrupted; its lifecycle is not relabeled successful. Closure evidence remains under `native-0e9ddc68/evidence`.

Do not mark this task complete before current supported HTTP release integration and consumer readback. The historical selector-only deployment does not enroll the current HTTP service. Independent stores do not coordinate disk reservations. Declared byte admission is not a hard write quota or an automatic capacity queue.

Keep full output and binaries outside this source worktree and expiring scratch. After all own writers stop and the result is retained, mark the bootstrap using its original root. Close the worktree only after published/integrated HEAD is verified and no unique ignored/untracked output remains. Until then this worktree and bootstrap remain explicitly owned by this active task.
