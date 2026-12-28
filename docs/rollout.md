# Rollout with one command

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
installs nothing.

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

   After a successful apply, the command calls the local loopback MCP `workflow_list`, `workflow_get` and
    `workflow_save` tools, with the public origin's Host header. It updates only a saved copy whose exact source matches
    a Git version of the same workflow file, passing its current revision and any existing triggers; an absent trigger
    field stays absent so the new source can define it. A hand-edited copy is left alone and named in one `attention:`
    line. Conflicts and other save failures are attention lines and never roll back the release; a lost save response is
    reported as unknown, not as unchanged. `back` uses the same route, comparing the saved text against the newer
    release's file history before saving the restored file.

`apply` and `back` run in a systemd unit of their own, `herder-rollout`, because the restart ends every process that
herder started, and an agent that asked for the rollout may be one of them. The output is also in
`~/herder-artifacts/rollouts/<sha>/apply-here.log`. While that unit runs, a second one cannot start.

No step needs administrator rights. The folder of the web UI, `/var/www/agent-herder-ui`, belongs to the user who
rolls out (`ui.rs`; on a new machine give it to that user once).

The command renews itself: after a clean rollout `~/.local/bin/herder-rollout` is the one of the version that runs.
The first time, take it from the `release-binaries` of any green main.
