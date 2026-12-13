# Release guard simplification

The deploy guard for the Rust HTTP runtime (`deploy/fleet/`) grew a lot of
machinery that never survived contact with a real deploy on server-100.
This plan separates what earns its place from what only blocks releases,
and lands the removal in the same PR.

## What the guard checks today

| Check | Where | Verdict |
| --- | --- | --- |
| Candidate is merged into origin/main; every live witness (node-config sourceSha, the running process's exe-path revision) is an ancestor of the candidate | `main_guard.check_deployable` | Keep. Owner rule: unmerged branches must not reach the live node, and a rollout must never discard live commits — including the revision the process actually runs, which is now checked even when node-config is drifted. This holds for ordinary rollouts; the documented escape hatch `AGENT_HERDER_EMERGENCY_UNMERGED_ROLLOUT` (reason required, journaled) remains. |
| Candidate manifest + binary hash agree (`rust-runtime.json`) | `rollout-rust-http.candidate`, `check-rust-http` (green) | Keep. Cheap, catches a corrupted or mis-staged binary before the service is touched. |
| Full snapshot before every switch (node-config, drop-in, current link) + verbatim restore on rollback | `rollout-rust-http` backup / `restoration_snapshot` | Keep. This is the actual safety net; the owner named it as useful. The manual `rollback` is promised for transitions between Rust releases that left a complete snapshot; a first plain rollout over a Node/TS runtime has no rust receipt, so `rollback_plan` refuses it (same wording as `docs/dev-release.md`). A promote that cannot leave a restorable snapshot (a rust-http current without a drop-in) is refused before the unit is stopped. |
| New process answers `tools/list` with canonical Host/Origin | `mcp_ready` | Keep. The owner named it as useful. The probe passes on either acceptable outcome: a 200 with the expected `tools/list` body, or a 401 carrying exactly the built-in OAuth door's `WWW-Authenticate` challenge (the door is closed and speaking OAuth) — so `mcpReady=true` proves the listener is up, not that an authorized client can list tools; that authorized check remains a separate step (`docs/dev-release.md`). |
| Readback that the new PID runs the new binary path | `active_generation` (exe path check) | Keep. Confirms the switch actually happened. |
| Restart only through the managed systemd unit | `--restart-cmd` validation | Keep. One line, prevents arbitrary restart commands. |
| Advisory reconciliation of node-config / current link / running process | `main_guard.reconcile_live` | Demote to advisory. The hard block fired on legitimate hand recovery (the 2026-12-13 drift) and forced manual state surgery before anything could ship. Drift is information for the journal, not a veto. |
| Scan of every same-uid `/proc` process for workflow-store writers | `verify_external_workflow_writers`, `workflow_stores`, `legacy_workflow_stores`, `check_rollback_workflows` | Remove. It broke every promote on server-100 (PermissionError on `sd-pam`, dumpable=0, commit 69457d78 was a one-line patch for one of its failure modes), and the real writer — the managed unit — is already coordinated by the stop/confirm/start sequence. Speculative `/proc` scans are not evidence. |
| FIFO resource lease with a pinned lease-client binary + sha + sha256 | `resource_lease.ResourceLease`, `--lease-client*` flags | Remove. Concurrent rollouts are serialized by two exclusive `flock`s: a unit-scoped lock (`~/.local/state/agent-herder/rollout-<unit>.lock` — one systemd unit is locked no matter which catalog names it) and the catalog's `.rollout.lock` for shared files. Same guarantee, no operator ceremony, no binary-identity puzzle. |
| Paired-release identity ceremony (config hash of the running process env, profile inode/ctime pinning, generation triple-checks) | `verify_process_selection` callers in `apply`, `preserve_authority`, duplicate CAS re-reads | Remove from promote path. Plain releases (the only kind shipped since 2026-12-11) skip it entirely; for paired releases the manifest is still validated by green, the old drop-in is still parsed and its public settings (port, profiles, web-root, origin) are still preserved, and rollback restores bytes verbatim. What remains is `verify_process_selection` itself, kept for the opt-in `same-revision-config` operation. |
| Opt-in `same-revision-config` CAS operation | `same_revision` | Keep unchanged (it is opt-in and not on the promote path). |

## Evidence from the 2026-12-13 deploy

- The first promote attempt failed before the unit was even stopped:
  `Permission denied: '/proc/10584/environ'` (`sd-pam`). The scan had never
  completed a real promote; it was introduced after the last successful one.
- The drift block (node-config bff131e vs running 039ebeef) had to be cleared
  by hand first; the paired-identity checks would have refused a promote on
  top of a hand-repaired unit forever.
- After removing the ceremony, promote completed on the first retry with the
  full snapshot, `mcpReady=true`, and a valid rollback plan.

## Kept invariants

1. Only merged origin/main code reaches the live unit.
2. Every promote leaves a complete rollback snapshot and receipt; `rollback`
   restores node-config, drop-in and link bytes exactly and restarts.
3. Promote only succeeds when the new process answers `tools/list` on the
   canonical origin and runs the candidate binary.
4. Public settings (port, profiles, web-root, public origin) cannot change
   silently between releases.
