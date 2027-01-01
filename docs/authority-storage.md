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

## Authority WAL unlink and replacement

The live owner holds `state.db.writer-lock` for its lifetime. Other Herder
processes can read the authority but opening a writer reports which database is
already owned. Do not remove the lockfile. The owner also keeps a SQLite WAL
connection open without a read transaction: older clients do not honor the
Herder lock, but still cannot take the exclusive SQLite lock required to
checkpoint and unlink the WAL on last close.

`state.db-wal.anchor` is a hard link to the current WAL, not a backup. Keep both
names as well as `state.db` and `state.db-shm` out of file-copy, restore and
cleanup operations while the owner is running. If only the WAL name disappears,
Herder puts back the original inode, not a copy under the old SHM, and retires
the old descriptors as their leases finish. Herder publishes a standalone
`authority-rescue-*.db` and logs its path. If an inode was replaced, Herder keeps
the conflicting files, saves what it can still read, and does not adopt the
replacement or rewrite the authority's binding.

If startup says that the anchor and WAL differ, or the log requests offline
recovery, preserve the original database, all sidecars and the rescue file.
Stop writers before reconciling copies. Verify the authority's gate, generation
and database-inode binding before resuming; a rescue file is a data source, not
a drop-in authority. On rollback to an older binary, preserve the anchor as
evidence before doing any offline journal-mode conversion, and do not leave a
stale anchor alongside a different WAL on the next upgrade.

### 31 December 2026, server-100

The rescued base file has mtime `08:42:00.839998010 +0300`; the separately
rescued WAL has 95,126,712 bytes. The first checkpoint I/O error was reported
at about 08:48 MSK; the observed startup of `4f6c3653` at 08:59:59 cannot
explain the first error. The surviving syslog and sudo journal do not identify
an unlink of this path in the first window. The oldest local audit rotation
available on 1 January starts on 1 January, after the incident.

`cad7d1f3e:crates/herder/src/store/authority_wal.rs` opened a new connection
by pathname for every checkpoint, while the pooled connection kept the old
handle. This explains why a pathname change could yield repeated I/O errors;
it does not identify who changed the directory entry. An isolated SQLite
reproduction with two processes showed that ordinary close of the second
connection leaves the WAL in place when the original database remains open.
Unlinking it, then acknowledging another commit and killing the writer, lost
both rows on restart; relinking the original inode preserved both rows. The
process or command that removed the production WAL remains unproven.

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
