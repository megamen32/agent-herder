# Daily shared memory on server-100

`memory-tidy-daily` is one durable saved workflow on `opencode-noticeplace-local`.
The owner process saves it on first startup of the release, schedules it at
03:15 UTC and respects a later manual disable or deletion. There is no separate
scheduler or MCP tool. Other profiles sharing the workflow store leave its cron
slot for the OpenCode owner to admit. The operative source is the recipe in
`crates/herder/src/workflows/memory_tidy.rs`.

The Rust host reads registered sessions through Herder's normal scoped Fleet
reads. A session must have a terminal/idle listing state and a proven final
answer. A timestamped initial message in a session that Herder attributes to
the owner is eligible as an owner source; a later `user` row or a worker's
quote of the owner isn't proof. The source link names the exact native session
and message. Tool rows, attachments and provider reasoning are not sent to
the reviewer. Missing reads do not pass for negative evidence. On first run
the scan looks back one day; a partial fleet reading keeps a retry window and
already completed reads have per-project receipts. The adapter's available
transcript tail bounds what can be learned.

Projects are the existing lowercase directories of `~/memory`. Tidy requires
24 hours and at least ten distinct record changes; until the first tidy,
compare against the last Git tree already a day old. Fill need not wait for
tidy. Rust sends reviewable text to ChatGPT Instant (`chatgpt-pro100-srv`) or,
if its ask fails, Luna. The Luna child has a deny-all tools policy except
provider access. Code anchors are checked against a local checkout, when one
is available; Git subjects and anchor observations are verification, not
sources of new facts. Targeted `project_memory_read` calls count as observed
uses. Direct file reads aren't measured, so an absent or old count alone
doesn't establish disuse.

New records explicitly mark whether they are owner decisions. Older files
often put decisions under `type: project`; an unclassified file is protected
until `claude-shared-memory` verifies that it can be marked
`owner_decision: false`. `type: user` and `kind: decision` are protected
regardless. Model answers cannot change the classification of an existing
protected record; a newer attributable owner message can replace that record
under its original title. No destructive changes to an unknown/ambiguous
record or path are proposed for acceptance.

The host validates the whole proposal for each project, then applies the
accepted projects together. Only the touched files go into the local Git
checkpoint and apply commit; unrelated staged or dirty paths are left alone.
If the pre-image is already in `HEAD`, that commit is the checkpoint. Replay
uses `.git/herder-memory-tidy/pending.json` and the run's receipt, not another
model answer or an assumption that an interrupted write didn't happen.
A conflicting hand edit leaves the journal and the edit in place. Look at
`pending.json`, the touched files and `git log` before retrying. Do not copy
this folder, its receipts, or its Git history into a shared repository.

## Acceptance and undo

1. After deployment, read `workflow_get` on `opencode-noticeplace-local` for
   `memory-tidy-daily`; `show: "automations"` must show exactly one enabled cron.
2. Run with a fresh request key, once there is a project due with a known
   non-decision that should be removed and a recently finished session with a
   durable new fact. Inspect the completed result (`projects`, `warnings`,
   `undo`) and `git -C ~/memory show <undo>`. Expect a sensible addition and
   removal, not a change made just to meet a count.
3. Run again with a different request key and no new sessions or intervening
   edits. Expect zero counts and no `undo` commit. The saved `daily-check`
   result exposes the per-project numbers as `result.memory`. The counts and
   warnings do not go into a letter, a repair item, or a message to the owner.
   Direct questions for this item to `claude-shared-memory`.
4. `git -C ~/memory revert --no-edit <undo>` reverses the complete apply
   commit (all projects), not the separate checkpoint. Do not clear anybody
   else's staged edits to perform this check. Compare the touched files with
   `<undo>^`; record the result of live acceptance in the task's PR.

Design references: OpenChamber's `packages/web/server/lib/agent-memory/dreaming.ts`
for the change threshold and tidy evidence, and Codex's
`codex-rs/memories/README.md` for finished-session extraction and usage.
No source from either implementation is embedded in the workflow.
