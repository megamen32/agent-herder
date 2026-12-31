# Rollout with one command

## Workflow journal upgrade and `back`

Stop all owners sharing a state directory before switching versions. On first open
Herder replaces `state.workflow-jobs.json` atomically with an index. Each digest
names a sibling `state.workflow-jobs.run-<digest>` containing one full job.
Keep these together when copying state. History and lock paths stay unchanged.
Rollout reads the same id, request key and state from the index.

Releases from #1879 on (c838472f and later) read the index, so `back` to one of them
keeps every run and writes full jobs again on the next change. Do not go back
behind #1879 while the index is in use.

`herder-rollout` (`crates/herder-rollout`) installs a finished main on the server it is started on. Anybody who
leads the work can run it as the ordinary user; nothing has to be prepared by hand.

    herder-rollout status        # what runs, and the newest main with green Linux CI
    herder-rollout plan [SHA]    # everything up to the restart; the running herder stays as it is
    herder-rollout apply [SHA]   # the same, one restart, the checks, the web UI
    herder-rollout back          # return to the version before, UI included

`plan` and `apply` take `--drop-owner INSTANCE` (more than one is fine): the new start leaves that owner out. Its
profile and database stay on disk, and `back` returns to the start line that had it. Without the option a rollout
never loses an owner.

Without a SHA, it takes the newest push to `main` whose `fleet-session.yml` jobs
have all completed successfully or been skipped, ignoring macOS jobs. A failed,
cancelled or waiting Linux job still holds that commit. An explicit SHA can also
use a successful manual or branch build; a manual run on `main` that skips
everything is not a build. If a newer push replaced a waiting run, use the newer
one or build on a branch `build-<sha>` (docs/dev-release.md).

On server-100 the saved [`linux-dev-rollout` workflow](../deploy/workflows/linux-dev-rollout.json)
calls `herder-rollout auto` every minute on `opencode-noticeplace-local`, without a
GitHub self-hosted runner. To restore the schedule on a fresh workflow store,
pass that JSON object to `workflow_save` on the server. It waits harmlessly
while the installed command predates `auto`; bootstrap it by the normal
rollout of the release that introduces the command. Do not schedule a second
copy. The workflow launches the same detached rollout unit and exits before
the unit waits for quiet. The unit's log is
`~/herder-artifacts/rollouts/<sha>/auto-here.log`.

Automatic rollout never installs an older commit. Once an activation has been
attempted, the scheduler does not try that SHA again after a rollback. Use
`herder-rollout apply SHA` to retry it deliberately, or let the next ready
commit install. To pause automatic updates, disable the cron through
`workflow_automation_update`; `back` and its snapshot are unchanged.

What `apply` does, in order:

1. Downloads `release-binaries` and `web-static` of that run, compares them with the sha256 GitHub gives, and
   repeats a torn download up to four times. Nothing is compiled on the server.
2. Reads how herder runs now from its systemd drop-in: port, profiles, web root, origin, process configuration.
   A flag it does not know stops the rollout before the restart, so no setting is lost silently.
3. Gives every adapter that runs a program of the running version the same program of the new one. The bytes
   decide, not the adapter's name; an adapter with a program of its own stays as it is. The old profiles stay on
   disk, so the way back is complete.
4. Builds and checks the release and asks `rollout-rust-http.py` for its plan.
5. Waits for a quiet moment: up to 5 minutes while an adapter writes into a chat (browser adapters mark both ends of a
   write in their `native-diag.log`; a cut one ends as "unknown"), up to a minute for a running workflow. Then it goes
   on in any case. A holder of `herder-restart` is named, never waited for.
6. Restarts, once. The script watches the new version and returns to the old one by itself when it does not settle.
   The command returns as well when an adapter that ran before is still absent after three minutes.
7. Publishes the web UI, and prints how the old version stopped (a panic on its way out is only told), workflow runs
   that failed or vanished with the restart, and panics of the new version. Whatever is not as it should be is an `attention:` line and a non-zero code.

8. Moves the adapters that herder reads from its own list (`--owner-profile-list`) and that run a release program:
   `adapter_refresh.py update`, without another restart. One that does not come up keeps its old program, which goes
   on working, and is an `attention:` line. `back` leaves them on the newer program.

9. Saved workflow copies follow the release. The command itself does not touch them: it has no local way to reach
   `workflow_save` without a secret. Instead the new herder does it when it starts after the restart, from the
   `crates/herder/workflows/*.ts` texts compiled into its binary. A saved workflow with the same name as a file is
   replaced only when its saved text is one herder shipped: a Git version of that file
   (`crates/herder/workflows/history.sha256`) or a release text an earlier start recorded in
   `<store>.release-sources.json`. The save is the ordinary one with the copy's current revision; triggers, schedule,
   state and budgets stay. A copy somebody changed by hand stays and is named in one `attention:` line in herder's log;
   a revision conflict or another failed save is an `attention:` line too, is not retried, and never stops herder or
   the release. `back` gets the same for free: the older herder starts and finds the newer text in the record, so the
   copy returns to the older text. A workflow that is not saved is not created. A changed workflow file needs its new
   hash in `history.sha256` (a test names the line to add).

`apply` and `back` run in a systemd unit of their own, `herder-rollout`, because the restart ends every process that
herder started, and an agent that asked for the rollout may be one of them. The output is also in
`~/herder-artifacts/rollouts/<sha>/apply-here.log`. While that unit runs, a second one cannot start.

No step needs administrator rights. The folder of the web UI, `/var/www/agent-herder-ui`, belongs to the user who
rolls out (`ui.rs`; on a new machine give it to that user once).

The command renews itself: after a clean rollout `~/.local/bin/herder-rollout` is the one of the version that runs.
The first time, take it from the `release-binaries` of any green main.
