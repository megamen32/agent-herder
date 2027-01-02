# FastAgent coding worker (Linux)

Install the pinned CLI under the account running the worker:

```sh
uv venv --python 3.13 "$HOME/fast-agent-venv"
uv pip install --python "$HOME/fast-agent-venv/bin/python" --prerelease=allow fast-agent-mcp==0.11.9 'httpx<1'
install -d -m 700 "$HOME/.fast-agent"
```

Use the [Retry-After launcher](../deploy/fast-agent/fast_agent_herder.py) with
FastAgent's own virtual environment. For a numeric `Retry-After` header, it
uses the provider's delay (capped at 600 seconds), plus a small random spread,
instead of exponential backoff. Without a usable header it keeps FastAgent's
default delay.

```sh
install -Dm644 deploy/fast-agent/fast_agent_herder.py "$HOME/.local/lib/fast-agent/fast_agent_herder.py"
install -d "$HOME/.local/bin"
cat > "$HOME/.local/bin/fast-agent-herder" <<'EOF'
#!/bin/sh
exec "$HOME/fast-agent-venv/bin/python" "$HOME/.local/lib/fast-agent/fast_agent_herder.py" "$@"
EOF
chmod 755 "$HOME/.local/bin/fast-agent-herder"
```

Use a dedicated home. Configure the model provider there in `fast-agent.yaml` and put its key only in `fast-agent.secrets.yaml` (mode 0600). Use trusted worktrees: `go -x` enables shell commands as this account. Make git and the required build tools available on the runner PATH.

Register this owner under the existing node's protected profile, substituting its principal, executable and paths. Omit `ahap_script` and `ahap_base_url`.

```json
{
  "kind": "fast-agent", "instance": "fast-agent-local", "node": "local",
  "principal": "owner", "executable": "/home/owner/bin/herder_native_stdio",
  "code_home": "/home/owner", "cwd": "/home/owner/worktrees", "restrict_cwd": false,
  "ahap_env": {
    "FAST_AGENT_BIN": "/home/owner/.local/bin/fast-agent-herder",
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

`session_create` selects the model (default: Astra low). `deliver_message` returns
admission; follow status and messages for completion. The detached helper writes
receipts and usage under `herder-workers/<Herder ID>`. It connects a new native
session as soon as `sessions/<FastAgent ID>/session.json` and FastAgent's local
ownership record identify it, without waiting for the end-of-turn trajectory.
The answer comes from the last agent step for the current turn in that
trajectory, not from CLI progress output. Earlier provider errors followed by
a retry do not mark the turn as quota-exhausted.

A restart does not replace a living CLI. After both the helper and the CLI are
gone, Herder keeps the original turn and receipt, resumes the verified session
when possible, or starts a new session in the same worktree with the original
task and instructions to inspect existing work and delivery receipts first. The
turn stays running during recovery. The shared runner limits consecutive
short-lived recoveries without progress, not the total number of rollouts. If
it cannot restart the worker, hand-out releases the item without charging a
try or imposing the usual lost-worker delay. Explicit stops, provider quota
refusals and ordinary worker errors still take their normal paths. Reuse the input ID to check admission rather than delivering the
task again.

On Linux, a detached helper owns one turn. Before publishing a stop or a completed result, it kills and reaps that turn's local CLI descendants, including commands that started their own process group or session. If the helper was killed and the CLI still holds the turn lock, the runner honors a stop for that turn by signalling only the exact recorded CLI generation. It waits for the lock to be released before publishing the stopped state. Neither path promises cleanup of jobs on external services; after a helper is killed, descendant cleanup is not guaranteed.

**Undo:** remove the places, let active turns finish or stop them, then unregister `fast-agent-local`. Keep both directories for recovery. For older native histories, select `kind: fast-agent-archive` on a separate read-only profile with `FAST_AGENT_HOME` pointing at the old home.
