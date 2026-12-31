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

## Rolling back standalone AHAP workflows

A binary from before #2158 does not run standalone AHAP workflows. On that
version, saved schedules do not fire and in-flight runs are **held**: the
owner registry may show `interrupted`, but retains the run ID and the original
turn receipt. Keep the same owner instance, database, workflow definition and
job files (including the index siblings), and AHAP runner home. Do not start a
replacement run or resend the prompt. After restoring an AHAP-workflow-capable
version, check the original run ID and the schedule; the workflow engine
reconciles the existing receipt rather than sending the turn again.

A held workflow does not keep a provider process alive. If the restart would
kill a turn whose result the runner cannot recover, let that turn finish
before switching versions. Use the same state on rollback; do not restore
a pre-turn copy of the stores. Keep #2158's existing rollback procedure until
the two-binary CI test passes and the rollout path is accepted.

`herder-rollout` (`crates/herder-rollout`) installs a finished main on the server it is started on. Anybody who
leads the work can run it as the ordinary user; nothing has to be prepared by hand.

    herder-rollout status        # what runs, and the newest main that CI finished green
    herder-rollout plan [SHA]    # everything up to the restart; the running herder stays as it is
    herder-rollout apply [SHA]   # the same, one restart, the checks, the web UI
    herder-rollout back          # return to the version before, UI included

`plan` and `apply` take `--drop-owner INSTANCE` (more than one is fine): the new start leaves that owner out. Its
profile and database stay on disk, and `back` returns to the start line that had it. Without the option a rollout
never loses an owner.

Without SHA it takes the newest main whose whole `fleet-session.yml` run is green. A red or unfinished run
installs nothing. Do not start that workflow by hand on `main`: it skips every job, because the push already has its
own run. A commit whose waiting run a newer push replaced: take the newer one, or build it on a branch
`build-<sha>` (docs/dev-release.md).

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
