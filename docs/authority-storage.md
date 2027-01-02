# Owner authority storage

At owner startup, the pinned authority enables WAL. Per database, one process shares
16 read-only connections (opened on demand) and one writer. A FIFO permit precedes
the cross-process file gate. Immediate operations never jump the queue; bounded
calls keep their deadline. Never hold a transaction across a network call. The
writer is an exclusive reusable connection, not a thread that replays failed jobs.
Returning a connection rolls back an unfinished transaction. SQLite busy timeout
is 5 seconds; an optional rule hint does not wait. A restart can advance a passive
watchdog check, but reservations and delivery keys stay durable.

Check `authority operation=pool` for opens, reuse, waits and timeouts. Durations
over 250 ms log separately for queue, checkout and first mutation to commit hook
or rollback. Checkout includes gate time and is not transaction duration. If a
serving owner cannot pin the authority and enable WAL, it reports why before
serving. Check the gate and journal mode before retrying. Back up with SQLite online
backup, never copy a live `state.db` alone. Compare per-owner list latency and
`scope_unavailable` counts under concurrent callback scans before and after rollout.

WAL is persistent across binary rollback. Check `PRAGMA journal_mode` before
and after a rollback. To restore DELETE, stop all owner processes and other
clients, take an online backup, run `PRAGMA wal_checkpoint(TRUNCATE)` and verify
the busy result is zero. Then run `PRAGMA journal_mode=DELETE` and verify `delete`
on a fresh connection before starting the older binary. Never delete sidecars by hand.

## Detached authority files

The serving process holds an exclusive advisory claim on
\`state.db.herder-writer.lock\`. A second serving owner targeting the same
database is refused before its roster or background writers become active.
The running owner is unchanged; use a read-only client, or retry after the
running writer has stopped. Ordinary Herder clients (including launcher,
registration, and permission commands) can still read and write through SQLite; their
connections disable checkpoint-on-close, which is the SQLite path that can
remove the WAL. Keep both lock files in place. The owner publishes the live
DB/WAL/SHM identities; independent clients check them before opening and
hold a shared \`state.db.herder-recovery.lock\` lease until SQLite closes. A
client that finds a mismatched identity or a repair in progress receives a
retry message instead of opening a new WAL over a detached one.

The owner also keeps an SQLite connection open so a legacy client's ordinary
close cannot become the last SQLite close. Advisory locks cannot prevent old
binaries or arbitrary same-user programs from explicitly deleting or moving
files. Run those on an isolated copy or grant them read-only filesystem
access; never run two writable serving releases on the same authority.

If the DB, WAL, or SHM identity changes, Herder drains local and cooperating external leases
and backs up the still-open SQLite connection to a fresh \`authority-rescue-*.db\`
beside the database. If only the WAL name is missing, it checkpoints the original
open WAL into the original pinned main inode and reopens normal service. A busy
checkpoint keeps the old handles and the same rescue copy for another attempt;
the monitor retries after the reader releases its transaction. Look
for one \`authority operation=rescue … status=resumed\` entry. If it cannot safely
resume, \`state.db.herder-recovery-required\` points to the saved copy and prevents
a subsequent Herder from silently serving the changed files. Reconcile under
the normal offline authority procedure, keeping both the rescue and the
displaced files; move the marker aside only once the reconciled store and its
authority pin have been verified. A failed backup leaves the original
connection open for retry.

### 31 December 2026, server-100

The first logged disk I/O checkpoint failure for PID 3916316 was at
08:48:45 MSK (\`journalctl --user\`); the main file in the rescue had mtime
08:42:00. The saved WAL came from deleted inode 12810156. The retained journal
has no matching audit path for that inode or the live \`state.db-wal\` in the
window. Audit does show a copy of workflow JSON to
\`~/.cache/herder-audit-old-workflow-reading/authority/\` at 08:47:45–08:47:55;
the copy of \`state.db\` itself was logged at 08:52:29, after the first error.
Neither entry records an unlink. The reported 08:59:59 start of 4f6c3653 is
also too late to explain the first failure. The actor that unlinked the WAL
remains unconfirmed. The checkpoint code in cad7d1f3e explains why failures
recurred: it reopened the database by name, independently of the pooled
writer's already-open WAL.

[The deployed owner refresh](https://github.com/megamen32/agent-herder/blob/cad7d1f3efe7ec57035d433db66ec731964b9a04/crates/herder/src/bin/herder_native_stdio/owner_refresh/run.rs)
could also revalidate a profile in the serving process. The old validator
closed a raw descriptor on the authority's main inode. On POSIX that releases
the process's SQLite locks on that inode, so an independent legacy connection
can obtain the exclusive lock for last-close checkpoint and unlink the WAL
while the serving process still has it open. An isolated SQLite/strace
reproduction is recorded in [PR #2303](https://github.com/megamen32/agent-herder/pull/2303).
Profile validation now checks metadata and opens the database only through
read-only SQLite. The reproduction is evidence of a deletion mechanism, not
of which process ran it during the incident.

## PostgreSQL cutover

Move when multiple hosts must write, or queue timeouts persist after long writer
leases are removed. A second backend is not yet a configuration change.

1. Keep admission and snapshot callers on `store/authority.rs::AuthorityStore`.
   Extract remaining SQL from `application/scoped_stop/{storage,registration,
   message_index,wait_automation}.rs`, `application/completion.rs`, and
   `bin/herder_native_stdio/{owner_policy,owner_reads,owner_callbacks}.rs` into
   backend operations. `store/{intents,lineage,session_bindings}.rs` and schema
   migrations own the other SQLite-specific queries, triggers and version checks.
2. Replace inode/flock fencing with transactional generation checks and advisory
   locks, rowid ordering with explicit sequences, JSON1 with JSONB and FTS5 with
   a tested search projection. Use repeatable-read snapshots, unique admission
   keys and revision CAS. Run identical stop, authorization, contention, crash and
   no-replay tests against both adapters.
3. Freeze writes, drain leases, back up and import a consistent snapshot. Compare
   bindings, holds, generations, revisions and outstanding receipts. Shadow reads
   only; switch one writer at a time. Before reopening writes rollback can use the
   frozen source; afterwards reconcile new commits before switching back.
