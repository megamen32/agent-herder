# Herder helper ownership

Requested: item `agent-herder/herder-owns-its-helpers`, filed by `agent-herder-coordinator`.

The helper name, its operational settings, and its schedule are deployment data,
not branches in the Herder core or a table hard-coded in the machines page.
No existing helper, timer, cron entry, or data was removed.

| Candidate | Decision | Reason and source |
| --- | --- | --- |
| `build-keeper` | Separate, installer-managed | Manages host CPU/disk pressure for local builds. Source and unit example in `deploy/build-keeper/`. Build leases belong to the separate build-lease item. |
| `limit-readings` | Separate, installer-managed | SSH collection is a host integration; the core already reads the resulting limit files. `deploy/limit-readings/` holds the collectors; SSH aliases, account mappings, and the schedule stay local. |
| `limit-watch` | Separate, optional installer-managed diagnostic | The transient unit is a recorder for observing limit handover, not the handover workflow itself. `deploy/limit-watch/watch.py` takes the authority directory via local configuration; do not start recording on an unconfigured host. |
| `agent-session-copy` | Separate, installer-managed | Scheduled host backup needs explicitly chosen sources and storage, not goal decomposition. Source and existing unit examples are in `scripts/session_copy/`. |
| `release-reliability` | Separate, installer-managed | Publishes measurements to release pages; the reporter must not become part of the release gate. Source: `scripts/release_reliability.py`. |
| `main-compiles-mail` | Separate, installer-managed | Reads build status and mails the configured project channel. Keep the watcher at the host boundary, not in scheduling or merge decisions. Source: `scripts/main_compiles_mail.py`. |
| `fleet-agent-rules-sync` | Separate, optional installer-managed | Rules and skill mapping are operator inputs. The installer updates the program; it must not fetch another copy of itself from a fleet host. Source: `deploy/fleet-agent-rules-sync/`. |
| `cargo-target-sweep` | Separate, optional installer-managed | Manages local build output, not Herder work. Source: `deploy/cargo-target-sweep/`. Preview is the default; the installed program must not start deleting build output on a clean home. |
| `agent-herder-gemma-tunnel88` | Not a Herder helper to ship | A tunnel for one installation and one endpoint. The existing unit is untouched; this does not assert it is safe to turn it off. |
| `own-links-watch` | Separate, optional installer-managed unit | The live transient watcher uses a private account-link integration, not Herder logic. Ship the service template in `deploy/own-links-watch/`; the locally configured integration must stay out of the public release. No clean install should try to use or migrate an arbitrary path in `/tmp`. |
| `cron account-guard-copy` | Separate, optional installer-managed | Copies account guard configuration to explicitly configured hosts outside Herder. Source: `deploy/account-guard-copy/`. The cron entry remains until a verified timer cutover; do not run both schedules. |

The other files under `deploy/` are not automatically helpers. `fleet/`,
`nginx/`, `noticeplace/`, and the main `systemd/` units are deployment
machinery; the two reporter units are covered above. The top-level adapter
cards are configuration, `workflows/` contains workflow definitions, and
`scripts/` contains build tooling. The Codex account guard itself is a
separate hook, not the account-copy schedule.

## Local configuration for the imported sources

- Limit readings: `pull.sh SSH_ALIAS ACCOUNT_MAP_JSON` reads a mapping of quota
  cache keys to `[display name, plan type]` and writes `remote.json` in
  `LIMIT_READINGS_DIR` (otherwise the usual limit-readings state directory).
  The existing request collector takes its own local `accounts.json`. Use the
  configured filename in place of the old reading at cutover, not alongside it:
  duplicate files can report the same accounts twice.
- Limit recorder: `LIMIT_WATCH_AUTHORITY` selects the authority directory.
  `LIMIT_WATCH_LOG_DIR` and `CLAUDE_WORKER_DIR` override the local defaults.
- Rules sync: set `FLEET_RULES_SOURCE` to a trusted SSH alias, or pass
  `--master` for the local canonical rules. `FLEET_RULES_SKILLS`, if set, is a
  local JSON map of skill names to source paths relative to the remote home.
  Harness configuration cleanup is off unless explicitly enabled.
- Cache sweeper: pass `preview` (or no mode) to report candidates without
  deletion. Keep deployment-specific roots and exclusions in local settings.
- Account guard copy: supply destination SSH aliases as arguments.
  `WORKER_MODELS_FILE` can override the source file. Failures are returned to
  the caller; credentials and destination lists are not shipped.

## Live observation and undo: own-links watcher

On 30 December the unit was transient and executing `/tmp/own-links/watch.py`,
with an import from a second temporary directory. Only its two runtime files
and a snapshot of the prior log were staged under
`~/.local/share/agent-herder/helpers/own-links-watch/` (private permissions).
No diagnostics or secrets were copied into this repository. A persistent unit
and a drop-in for the current transient unit were written locally. After
`systemctl --user daemon-reload`, `systemctl --user show own-links-watch`
reported the new `ExecStart`, the new working directory, and the loaded
drop-in. The running PID was unchanged: that invocation is still the old
one and was not interrupted. The next start uses the persistent location.
The old files and live log are retained.

To undo the staged cutover without deleting files, move the local
`own-links-watch.service` and its `80-herder-durable.conf` drop-in out of the
user unit search path, then reload the user manager. The existing transient
invocation is unaffected. If it has already exited, restoring the old start
would require explicitly using the retained original command, not starting
a second copy beside the first.

## Installing and switching

The Linux release carries program files and `herder-helper-*` user units. The
installer writes the units into `$XDG_CONFIG_HOME/systemd/user`
(`~/.config/systemd/user` by default), points the local
`agent-herder/helpers/release` link at the released payload, and reloads the
user manager if available. It does not replace legacy units, timers, or cron
entries, or restart their running processes. macOS has no systemd helpers.

Configuration is placed in `$XDG_CONFIG_HOME/agent-herder/helpers/<id>.env`
with private permissions. An empty file means the local defaults are
intentional; a missing file prevents starts. Most units accept `ARGS` in
systemd `EnvironmentFile` syntax. For example, limit readings needs the SSH
alias and the full path of the account map; session backup needs a private
absolute destination followed by optional `--ssh` aliases; the cache sweeper
always runs `preview`, not `apply`. For the link watcher, the private
`watch.py` and its dependencies stay under
`$XDG_DATA_HOME/agent-herder/helpers/own-links-watch/` (default
`~/.local/share/agent-herder/helpers/own-links-watch/`). The bundled
launcher uses that same directory for the command, working directory and
log, including on systemd releases before the shared-data specifier.
The bundle does not
contain them.

To activate a configured helper during installation, run
`install.sh --enable-helper <id>` after checking that its former schedule
will not run alongside it. By default, installation registers all helpers
but does not start unconfigured or legacy work. Upgrade and rollback between
helper-capable releases change the program without reenabling a helper that
was switched off. Rollback to a release before helpers leaves their last
installed version and state intact.

For a cabinet deployed by a separate rollout mechanism, do not switch its
binary with `install.sh`. Verify and extract the matching Linux release
under a durable `releases/<version>` directory, then run its
`install.sh --helpers-from <release-directory>` in the cabinet user's
session. This uses the same registration step, without moving the cabinet's
current or previous links. Repeat with the previous helper-capable release
to undo a helper payload update. `--enable-helper <id>` still requires
configuration and an explicit cutover; registration alone starts nothing.

The machines page shows only the **local** installer-managed units of the
cabinet serving it. To transfer a legacy helper, compare settings, record
the before state, arrange the cutover of the old schedule, and enable the
replacement. To undo, disable the replacement and restore the recorded
legacy scheduler state. Do not remove any unit file, cron entry, log, or
private integration, or run both the cron and the timer for account-guard
copy.

## Live observations and remaining acceptance

On 30 December a Linux release was built from this checkout and installed
under a clean home with a separate systemd user manager and session bus.
`--enable-helper cargo-target-sweep` produced `UnitFileState=enabled` and
`ActiveState=active` for the timer. Starting its preview against an empty
fixture directory gave `Result=success` and
`ExecMainStartTimestamp=Wed 2026-12-30 07:07:15 MSK`. There were ten installed
services and seven timers, with no unit commands using `/tmp`. Disabling the
timer and installing a second release left it at `UnitFileState=disabled`
and `ActiveState=inactive`. No network helper or production schedule ran
in the fixture.

A follow-up smoke check built the actual `/machines` UI and registered the
Linux helper payload with `--helpers-from` in a separate systemd user manager
and session bus. The browser used a fixture HTTP bridge to that manager, not
the production Rust HTTP service. For `cargo-target-sweep`, the page showed
the preview's last run (`Result=success`). The browser switches matched
independent `systemctl show` readings:

| Page switch | `UnitFileState` | `ActiveState` |
| --- | --- | --- |
| Off | `disabled` | `inactive` |
| On | `enabled` | `active` |

Reloading the page read the on state back. Helper-only registration left the
cabinet `current` and `previous` links untouched. No production timer or
browser profile was used.

The follow-up operator report in #1969 recorded a reversible
`own-links-watch` cutover to durable files, keeping the old files for rollback.
That production receipt is historical; the current process was not checked
or changed by this source-only reconciliation. Live acceptance remains
separate: after the guarded rollout and registration, repeat the off/on
read-back on the authorized machines page and record the watcher PID and
its durable command line.
