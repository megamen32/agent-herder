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

`session_create` selects the model (default: Astra low). `deliver_message` returns admission; follow status and messages for completion. Reuse the input ID to check admission. The detached helper writes receipts and usage under `herder-workers/<Herder ID>`.

A service restart can kill both the turn helper and its CLI, before FastAgent writes the final trajectory. FastAgent 0.11.8 or newer writes a session start record to its ATIF v2 event journal before processing the prompt. Herder reads that record from the interrupted turn's private capture and verifies it against `sessions/<FastAgent ID>/session.json`. Once the old process is gone, it can resume even the first turn under the original Herder receipt, with the same native ID and the original brief for context. It never picks the latest native session or another run's capture.

A confirmed interruption with no verified session reopens a hand-out item without using a try or imposing a retry delay. The next worker is told to inspect the existing worktree, branch or PR. If the process state cannot be verified, inspect history before issuing a fresh instruction. Ordinary failures and quota outcomes keep their existing handling. ATIF captures can contain prompts and tool data: the per-generation directory is private and is removed on normal completion, or when recovery replaces a cut generation.

On Linux, a detached helper owns one turn. Before publishing a stop or a completed result, it kills and reaps that turn's local CLI descendants, including commands that started their own process group or session. This cleanup does not stop jobs submitted to an external service or cover a `SIGKILL` of the helper itself.

**Undo:** remove the places, let active turns finish or stop them, then unregister `fast-agent-local`. Keep both directories for recovery. For older native histories, select `kind: fast-agent-archive` on a separate read-only profile with `FAST_AGENT_HOME` pointing at the old home.
