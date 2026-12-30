# Exact-session wakes via workflow

The [saved recipe](../crates/herder/workflows/cadence.json) is a `workflow_save`
argument object. It runs once per slot, resolves the native session on the
owner, registers one absolute `wait_register` slot, sleeps until the deadline
and reads `automation_get`. Only a matching confirmation or a proven skip
starts the next run. There is no per-session cron or scheduler daemon.

## Cutover

1. Stop **all** legacy writers. Back up `autopilot-live/cadence.json` with
   its original permissions. Keep the backup outside the checkout.
2. Deploy the slot-capable owner. The importer and workflow need the same
   configured Fleet relay and Herder MCP target, principal and instance.
   Check native session registration, automatic continuation and workflow
   permissions first. `herder()` reads locally; `mcp()` writes via that target.
3. From the repository root run:

   ```sh
   cargo run --locked --manifest-path crates/herder/Cargo.toml --example import_cadence -- /absolute/path/cadence.json "$HERDER_TARGET"
   ```

   The importer freezes the old rows and saves the original import payload
   under the existing generation and revision fences **before** remote writes.
   Rerun against the same file and target after an interrupted import. Stable
   keys and creation revisions prevent resetting a running recipe. Do not edit
   the frozen file. `complete` is ignored. Paused and blocked rows stay paused;
   `dispatching` and `delivery_unknown` require reconciliation by `inputId`
   against the original owner before any resume. No input is replayed.
4. Inspect `workflow_status` for each returned run and `workflow_state_list`
   with `name: "cadence"`. An accepted run is not proof of an armed wait:
   verify `rule`, `session`, `request` and `due` against `automation_get`.
   An interrupted registration leaves a paused request. Look it up with
   `automation_list` by exact session and request before resuming.

The recipe keeps activation time and sequence. Intervals are 15 minutes
through hour one and 30 through hour two, capped at each boundary. Then use
the next strictly future `:45` UTC. Busy early slots defer. Busy hourly slots
or those at least a minute late are skipped without incrementing sequence.
An unknown delivery pauses for receipt reconciliation. Never treat a missing
receipt as proof of no effect.

## Control and rollback

Use `workflow_state_set` with the current revision, preserving the value and
setting `paused: true`. Retract the armed rule with `automation_delete` using
its revision (resuming arms a new one), then verify its status. Check in-flight registration by request
key. `workflow_cancel` ends the run; it does not pause or retract a wait.
To resume after reconciliation, clear the old rule only once settled, set
the next future deadline in milliseconds and `paused: false`, then call
`workflow_run` with `name: "cadence"`, `args: {key}` and a new request key.

To roll back, pause entries, cancel runs and disarm their waits first. Verify
there is no pending effect. Restore the backup with sequence and deadline
advanced past any confirmed new wakes; keep unresolved rows paused. Restore
the previous release and start only the old owner.
