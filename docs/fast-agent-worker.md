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

`session_create` selects the model (default: Astra low). `deliver_message` returns admission; follow status and messages for completion. The detached helper writes receipts and usage under `herder-workers/<Herder ID>` and resumes only the verified native session under `sessions/<FastAgent ID>`. Reuse the input ID to check admission. After an interruption of the helper or a kill of the CLI, Herder waits until both are gone. The first turn enables FastAgent's ATIF v2 event journal in a private, per-invocation directory. Its startup event identifies the native session before the final trajectory is available. Recovery checks that ID against its native `session.json`; it never guesses by looking for the newest session in the shared home. Herder resumes the same native session under the original receipt. If there is no verified session yet but the old process is known gone, Herder uses the original brief in the same workspace and tells the worker to find and continue the existing worktree. Recovery discards the private capture after use. If the recovery CLI cannot launch, the item is available for hand-out again without using a try. A missing process identity is not proof that the old CLI stopped. Quota failures allow hand-out fallback.

On Linux, a detached helper owns one turn. Before publishing a stop or a completed result, it kills and reaps that turn's local CLI descendants, including commands that started their own process group or session. This cleanup does not stop jobs submitted to an external service or cover a `SIGKILL` of the helper itself.

**Undo:** remove the places, let active turns finish or stop them, then unregister `fast-agent-local`. Keep both directories for recovery. For older native histories, select `kind: fast-agent-archive` on a separate read-only profile with `FAST_AGENT_HOME` pointing at the old home.
