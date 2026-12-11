# Storage task lifecycle, server100

Status: active implementation and private native acceptance. Owner: lifecycle_design_review_dec11.

- Worktree: /home/roomhacker/worktrees/agent-herder/storage-task-lifecycle-20261211
- Branch: feat/storage-task-lifecycle-20261211
- Original main base: bd4093c1b68eb8a40fcbb12291088927e407adfb
- Retained build logs, receipts, private stand records and runtime copies: /home/roomhacker/herder-artifacts/storage-task-lifecycle-20261211
- Bootstrap scratch: /home/roomhacker/ServersAdministartion/.tmp/expiring/storage-task-lifecycle-bootstrap-20261211
- The bootstrap holds its producer lock while writing, selects both Cargo directories on SSD, declares 32 GiB peak, and stops its own build group below the explicit 64 GiB test floor. Jobs=4 is an invocation choice, not a generic runtime CPU quota.
- Private test state: /home/roomhacker/.cache/hsl-tests-20261211. Short temporary paths are outside Git. Existing active directories were not moved when the new shared placement policy was installed.
- New native scratch root: /srv/agent-scratch/.tmp/expiring, device66307/inode2764217. The existing marker collector has separately accepted coverage.

## Evidence and remaining work

Frozen89e25fa1 passed scratch pure/native gates, targeted recovery tests and clippy. The first private stand exited before authority creation because sysfs showed the host mount's interface inventory; it is closed. The corrected stand proved loopback-only isolation, authenticated configured resource access, genuine blank native thread creation and registration. Its first process request was definitely refused with effect:none because native Codex owner composition omitted existing process control dispatch. That attempt is closed, with no execution/payload started.

The focused regression captured four failures against the old routing and preserved canonical wait/error behavior. The native owner composition fix connects existing process get/pause/reconcile and merges list/wait-status evidence, preserving authenticated identity and authority. Exact red/green receipts: logs/bootstrap-08-redb.json and logs/bootstrap-09-green.json under the retained artifact root. Real acceptance must use a newly built pair containing this fix and public wait_register, then get/pause/reconcile.

Do not mark complete before actual native acceptance, current supported HTTP release integration and consumer readback. The historical selector-only deployment does not enroll the current HTTP service. Independent stores do not coordinate disk reservations. Declared byte admission is not a hard write quota or an automatic capacity queue.

Keep full output and binaries outside this source worktree and expiring scratch. After all own writers stop and the result is retained, mark the bootstrap using its original root. Close the worktree only after published/integrated HEAD is verified and no unique ignored/untracked output remains. Until then this worktree and bootstrap remain explicitly owned by this active task.
