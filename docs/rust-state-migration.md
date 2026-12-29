# State migration and rollback rehearsal

**Decision: NO-GO for transferring writer authority.** On server-100 a registered fixture session held by TS accepted a Rust delivery. After Rust wrote a new hold, a fresh TS reader reported the new session unheld. One explicitly transferred pending input produced one native effect on two attempts, yet TS still considered that input pending after rollback.

## Inventory

Paths are relative to `/home/roomhacker/.local/state/agent-herder` unless qualified. Server-100 evidence is file or directory metadata and source-defined path resolution. Presence does not establish which optional overrides a running process selected. The environment and credential files were never opened. The Rust DB and gate are the explicit paths in a trusted owner profile. Fresh provisioning creates `herder-owner-home/authority/{state.db,gate,seed.json}`.

| State item | TS location / format | Rust location / format | Migration needed | Risk |
|---|---|---|---|---|
| Native IDs and visibility | Harness-owned sessions; local and fleet JSON materializations in `active-inventory.json`, `active-fleet-inventory.json` | Native adapter plus SQLite `session_bindings`, creator lineage, principal grants and generation-bound scope | import | Active inventory is partial. Binding a bare ID can expose a different account or host. |
| Session details / messages | `web-cache/session-details/<harness>/<digest>.json` quick view; source transcript stays in harness | Native messages plus `messages` and v4 search index | none for display cache | Rebuild from authorized native readers. A stale preview cannot prove admission. |
| Lineage / workspace | `~/.local/share/agent-herder/lineage.json`; `session-workspaces.json` default | SQLite `lineage`, registration workspace metadata | convert | Preserve parent, creator, sender and host. |
| Settings | `~/.config/agent-herder/herder.env`, `settings/{history.json,audit.jsonl}`, project/profile settings; optional fleet node-config JSON | Runtime config and SQLite `settings(scope,setting_key,value_json,...)` | convert | TS revisions, rollback history and policy semantics need individual mappings. Secret references require separate provisioning. |
| Coordination notes / ownership questions | `coordination-notes.json`, TTL, author, scope, closure | No corresponding notes reader found | convert | Open claims and questions disappear. |
| HumanStop | `human-stops.json` version 1, active/cleared records and stop provenance, companion lock | `holds`, `humanstop_holds`, authority, session scopes, interrupts and dispatches under the pinned gate | convert | Ordinary Rust delivery can reach a TS-stopped session. Recovery's optional legacy stop-file check covers a narrower path. |
| Pending delivery and Tasks | `deferred-messages.json` version 1, regular and exact-turn messages; waits also carry delivery state | SQLite `tasks`, `intents`, dispatch rows. Intent key is principal + target + request key, bound to payload hash | convert | Dropping a queued input loses work. Treating a completed input as pending permits replay. |
| Delivery receipts | `codex-delivery-receipts.json` and `.buckets/<prefix>.json` keyed by SHA-256(thread ID + NUL + input ID); `harness-mesh-receipts.json`; automation `autopilot-live/receipts.json` | `intents.native_receipt`, task result and adapter-native message identity | convert | A legacy digest alone cannot recover its input ID or principal. Preserve lookup evidence and correlate against native effects. |
| Schedules | `resume-after/wait_<id>.json` and `autopilot-live/cadence.json`. Legacy timed deliver uses resume-after. Canonical mode can delegate | Scoped wait rules in SQLite settings, Tasks/intents on execution | convert | Reconcile pending, fired and cancelled waits before enabling timers. |
| Resource ownership | Legacy `project-release-leases.json`; S21 facade reads external lease status; canonical paths may delegate | Storage manifest under an authority root, `resources/<resource>/owner.json`, OS lock on `guard.lock`, release receipts and migration occupancy | none for the same canonical authority; convert legacy leases | Copying a lock file cannot transfer its kernel lock. Fence old writers, compare owner, claim, fence and expiry. |

Observed roots include `resource-ownership-v1/{storage.json,resources}`, the session details directory, resume-after, both Codex receipt layouts, mesh receipts, settings history/audit and the active cadence file. The optional fleet node-config default was absent. No runtime lease was acquired.

## Existing migration mechanisms

* `crates/herder/src/store/{schema.sql,migration_v*.sql,mod.rs}` bootstraps and upgrades Rust schemas v1–v4. The scoped launcher checks database/gate inode and generation. A new DB under the old HOME does not consume TS state.
* `session.register` and approved existing-session enrollment establish exact native identity under a scoped principal. The fixture verifies two explicit registrations. Registration alone leaves legacy HumanStop, queue state and receipt history behind.
* `deploy/fleet/{prepare,apply}_resume_quarantine.py` stages and pins legacy waits, receipts and jobs after writer drain. The Rust quarantine reader reserves prior keys and blocks unresolved targets. This preserves evidence and fences execution. It does not reconstruct executable Tasks, a complete stop set, or a TS rollback export.
* Source entry points include `src/{active-session-inventory,human-stop-store,deferred-messages,resume-after-runtime,coordination-notes}.ts`, `src/adapters/codex-delivery-receipts.ts`, `src/web/{settings-store,session-details-cache}.ts`, and Rust `application/scoped_stop/{enroll,recovery_handoff,wait_automation,migration_quarantine}.rs` and `ownership/{claim,manifest}.rs`.

## Reproduce

Run `scripts/rehearse-migration.sh` on server-100. Requires Cargo, Python, Node, esbuild and the primary checkout's installed Node dependencies. The shell creates a new private run under `~/herder-artifacts/hx-rust-migration`, builds both locked binaries under the dedicated cache, and bundles four TS readers from the checkout under test. It publishes the full transcript as `rehearsal.txt` before returning nonzero for a failed check.

Only three allowlisted noncredential files are copied via `cp -a`. The harness deletes each raw scratch copy immediately after parsing and uses positive field projections, hash substitutions for opaque IDs, and synthetic stop evidence. This is a lossy sample taken while TS serves traffic. It is unsuitable as a backup or an atomic cutover snapshot.

Two controlled sessions, an exact-turn pending input and an independently readable prior Codex receipt are seeded on the TS side. The Rust owner runs on private stdio with the production bootstrap and a local AHAP fixture. No TCP listener or external harness is needed. The adapter counts every submission without deduplicating it. The two-attempt probe manually maps TS inputId to request_key on an explicitly registered session. Rust then creates, sends to and stops a new fixture session. After the owner exits, a new Node process opens the same TS files.

## Rollback and missing work, in priority order

1. **Stop admission and preserve identity (L).** Fence writers; stage verified (host, instance/account, native ID, principal) mappings and every active stop/release with provenance. Publish generation and bindings only when the complete stop set is installed. Verify blocked deliveries at the actual admission boundary.
2. **Reconcile pending inputs and receipts (L).** Carry original keys, scope, payload digest and native receipt. Check native state before retry and return the prior result on replay. Preserve lookup for digest-only history. Advance TS queue disposition consistently with the Rust journal. Include timers in the writer drain.
3. **Reverse new writes (L).** Quiesce Rust, capture a final journal boundary, map new sessions, holds/releases, messages, operations and receipts back to TS, stage JSON atomically, read it with TS, then reopen one writer. A pre-switch restore discards new work. Until reverse reconciliation is verified, keep the fenced ledger in maintenance after a failed switch.
4. **Remaining state (M–L per subsystem).** Verify settings revisions, open notes, schedules, ownership and multi-host/profile behavior with representative imports and conflict cases.

The rollback session check exercises the TS materialized inventory. A live native scan could rediscover a session; that would not restore its stop or settle its pending input. This rehearsal does not exercise real adapter effects, live writer drain, crash recovery during conversion, or full-fleet reverse reconciliation. No core-only patch can supply these cross-store guarantees.
