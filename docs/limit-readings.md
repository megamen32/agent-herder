# Limit readings from files

Some subscriptions are served by a machine whose API herder cannot read. A small job outside herder copies only their figures into `~/.local/state/agent-herder/limit-readings/<name>.json` (or `$AGENT_HERDER_LIMIT_READINGS_DIR`); herder joins each account to the plan of its provider as `file-<id>`.

```json
{"observed_ms": 1798515306077, "provider": "codex", "accounts": [{"id": "pro100", "plan_type": "prolite",
  "windows": [{"window": "weekly", "limit_window_seconds": 604800, "used_percent": 4, "reset_at": 1799105201, "observed_ms": 1798515306077}]}]}
```

1. `observed_ms` at the top (unix milliseconds) is when the file was written: older than 10 minutes or more than a minute in the future, and the file is ignored.
2. `reset_at` is in unix seconds; an ended window is dropped. A window observed more than 10 minutes ago is dropped too, except a week that has not ended.
3. At most 16 regular files of 16 KB are read; broken, too big or stale files count as absent, with one journal line when a file's state changes.
4. An account herder reads directly in the same pass wins when plan and `reset_at` (within 10 minutes) match, so no account appears twice.
5. The plan's headline (`used_percent`, `windows`, `pool`) stays as read; only `accounts` grows.
