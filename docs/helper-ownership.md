# Herder helper ownership

Requested: item `agent-herder/herder-owns-its-helpers`, filed by `agent-herder-coordinator`.

These are helpers, not workflows: they observe or maintain the host and do not
split an owner's goal. They stay outside the herder core, but are shipped by the
same release installer so a clean install has one source of truth. The installer
puts them below `AGENT_HERDER_HOME/helpers`; it never uses `/tmp` for a running
helper.

| Helper | Decision | Reason | Install/source |
| --- | --- | --- | --- |
| `build-keeper` | Separate program | Host process and disk pressure control; not herder scheduling. | `deploy/build-keeper/build_keeper.py` |
| `limit-readings` | Separate program | Reads host limits and feeds diagnostics; no workflow state. | Host-only candidate; installer reserves its manifest slot until its source is checked in. |
| `limit-watch` | Separate program | Host limit watcher, not a user goal. | Host-only candidate; installer reserves its manifest slot until its source is checked in. |
| `agent-session-copy` | Separate program | Periodic session backup is a host side effect, not orchestration. | `scripts/session_copy/` |
| `release-reliability` | Separate program | Publishes release measurements; it must not become core release logic. | `scripts/release_reliability.py` |
| `main-compiles-mail` | Separate program | GitHub/build notification edge, not the herder runtime. | `scripts/main_compiles_mail.py` |
| `fleet-agent-rules-sync` | Separate program | Copies operator rules to fleet machines; fleet-specific glue stays out of core. | Host-only candidate; installer reserves its manifest slot until its source is checked in. |
| `cargo-target-sweep` | Separate program | Local build-cache cleanup; no herder semantics. | Host-only candidate; installer reserves its manifest slot until its source is checked in. |
| `agent-herder-gemma-tunnel88` | Not needed any more | It names one owner's server/tunnel and therefore cannot be a product helper. Keep any installed copy untouched; do not reinstall it. | Not shipped. |
| `own-links-watch` | Separate program | Useful durable link watch, but `/tmp/own-links` is not an install location. | Move its state/program under `AGENT_HERDER_HOME/helpers/own-links-watch`; installer migrates the old path when present. |
| `cron account-guard-copy` | Separate program | Account-copy guard is a host safety edge, not herder core. | Host-only candidate; installer reserves its manifest slot until its source is checked in. |

The host-only candidates are deliberately recorded rather than deleted. Their
decision is reversible: once their source is committed, adding it to the
manifest is an installer-only change. No candidate is disabled or removed by
this change.

