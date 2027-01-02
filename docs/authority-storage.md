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
or rollback. Checkout includes gate time and is not transaction duration. A WAL
startup warning means check the actual journal mode. Back up with SQLite online
backup, never copy a live `state.db` alone. Compare per-owner list latency and
`scope_unavailable` counts under concurrent callback scans before and after rollout.

WAL is persistent across binary rollback. Check `PRAGMA journal_mode` before
and after a rollback. To restore DELETE, stop all owner processes and other
clients, take an online backup, run `PRAGMA wal_checkpoint(TRUNCATE)` and verify
the busy result is zero. Then run `PRAGMA journal_mode=DELETE` and verify `delete`
on a fresh connection before starting the older binary. Never delete sidecars by hand.

## Lost or replaced WAL

The owner holds exclusive admission on \`state.db.herder-writer.lock\`, and other
versions with this fence may only open the live store read-only. Do not remove the
lock file while any process may be using it. The owner also keeps a SQLite
connection open with a SHARED main-file lock. SQLite's \`sqlite3WalClose\` must get
an EXCLUSIVE main-file lock before unlinking the WAL and SHM, so older binaries
that do not know about the admission lock cannot remove them via last close.
This does not make arbitrary legacy writes or shell file operations safe.

The owner checks the device and inode of its main database, WAL and SHM on
checkout, on writer return, and on the WAL mover's idle tick. A missing WAL is
relinked from a private hard link only if the original database and SHM are still
in place and nothing occupies the WAL name. Never copy a different WAL into
place. If a file was replaced, the owner preserves the replacement and pauses
store access rather than writing to two histories. The
\`authority operation=recover\` report names the fresh SQLite snapshot; it is not
automatically merged or promoted over the live database. Compare the snapshot and
the named files before authorizing a restart with a replacement. A process killed
before detecting an unlink can leave a private \`.herder-wal-pin-*/wal\` behind:
retain it for reconciliation; never automatically replay an old pin. Only a
\`recovered.sqlite\` file (not a \`.tmp\` file) is a published snapshot.

### 31 December 2026 incident on server-100

The rescued main database has an 08:42 MSK last-write timestamp. The reported
first checkpoint I/O error is at 08:48, before the 08:59:59 start of release
\`4f6c3653\`. In \`cad7d1f3e\`, \`store/authority_wal.rs::checkpoint\` opened a new
read-write SQLite connection and there was no lifetime WAL admission fence.
SQLite last-close cleanup is a possible deletion mechanism, not evidence that
it happened in that interval: even that code needs an exclusive main-file
lock to unlink the WAL. The retained system and command logs reviewed for
08:42–08:48 did not identify an unlink, copy, or restore of the file. The
retained audit logs do not reach the incident. Attribution remains unknown.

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
