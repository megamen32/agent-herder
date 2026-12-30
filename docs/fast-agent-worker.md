# FastAgent coding worker (Linux)

Install the pinned CLI under the account running the worker:

```sh
uv venv --python 3.13 "$HOME/fast-agent-venv"
uv pip install --python "$HOME/fast-agent-venv/bin/python" --prerelease=allow fast-agent-mcp==0.11.8 'httpx<1'
install -d -m 700 "$HOME/.fast-agent"
```

Use a dedicated home. Configure the model provider there in `fast-agent.yaml` and put its key only in `fast-agent.secrets.yaml` (mode 0600). Use trusted worktrees: `go -x` enables shell commands as this account. Make git and the required build tools available on the runner PATH.

Register this owner under the existing node's protected profile, substituting its principal, executable and paths. Omit `ahap_script` and `ahap_base_url`.

```json
{
  "kind": "fast-agent", "instance": "fast-agent-local", "node": "local",
  "principal": "owner", "executable": "/home/owner/bin/herder_native_stdio",
  "code_home": "/home/owner", "cwd": "/home/owner/worktrees", "restrict_cwd": false,
  "ahap_env": {
    "FAST_AGENT_BIN": "/home/owner/fast-agent-venv/bin/fast-agent",
    "FAST_AGENT_HOME": "/home/owner/.fast-agent"
  }
}
```

For a different home, set `FAST_AGENT_HOME` on the job-cost reader as well. Use the same absolute directory. Example hand-out configuration:

```json
{"places": {
  "Astra": {"instance":"fast-agent-local","model":"responses.gpt-6.3-astra?reasoning=low"}
}}
```

`session_create` selects the model (default: Astra low). `deliver_message` returns admission; follow status and messages for completion. The detached helper writes receipts and usage under `herder-workers/<Herder ID>` and resumes only the verified native session under `sessions/<FastAgent ID>`. Reuse the input ID to check admission. After an interruption of the helper or a kill of the CLI, Herder waits until both are gone. If the helper checkpointed a terminal result before it died, Herder publishes that result under the original turn ID without rerunning the CLI. A cut first turn fails without replay because the native ID is unconfirmed. Later turns can continue once under the same receipt and native ID. If the outcome is unknown, inspect history before issuing a fresh instruction. Quota failures allow hand-out fallback.

Set `HERDER_DURABLE_WORKER_IDLE_TIMEOUT_SECS` in \`ahap_env\` to change the silence limit (a positive number of seconds, default 3600). Changes to CLI stdout, stderr, the trajectory, or `session.json` and `history_agent.json` in the session owned by that FastAgent process reset the timer. Other sessions' writes do not count. This is not a total turn limit; if none of these signals changes for the full interval, Herder kills the CLI process group and reports a failed turn. Increase the limit for work that is normally silent for longer.

**Undo:** remove the places, let active turns finish or stop them, then unregister `fast-agent-local`. Keep both directories for recovery. For older native histories, select `kind: fast-agent-archive` on a separate read-only profile with `FAST_AGENT_HOME` pointing at the old home.
