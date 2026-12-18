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
