# Codex Cloud tasks

Call `launch_codex_cloud` on the native owner MCP to run a task in an OpenAI-hosted Codex environment. Use the existing Claude Web conversation as the parent.

```json
{
  "repo": "megamen32/agent-herder",
  "branch": "main",
  "prompt": "Summarize the README in two sentences.",
  "name": "README summary",
  "sender": {
    "hostId": "claude-web",
    "harness": "claude",
    "nativeSessionId": "session_example"
  }
}
```

Supply `envId` to choose an environment directly or when a repository has multiple environments. Repository lookup uses the official CLI’s authenticated Cloud discovery. If discovery is inconclusive, the CLI can try the supplied repository or environment name. Omit `branch` for `main` or set it to the target branch. `attempts` is optional and defaults to one.

The launch response gives the task ID and URL. Once tracked, the task survives an owner restart. Herder backs off on inconclusive polls and resumes polling the same task. Terminal callbacks use the existing Claude Web completion outbox and include the task URL and available diff or PR information.

If submission is unconfirmed, check `codex cloud list --json` before submitting again. The existing Claude CLI callback transport cannot reconcile a remote send that succeeded but lost its acknowledgement. Confirmed receipts suppress later sends.

## Add the second and third accounts

Run these commands as the user who runs the native MCP. Complete each device
login with the corresponding ChatGPT account.

```sh
install -d -m 700 "$HOME/.codex-cloud-account2" "$HOME/.codex-cloud-account3"
CODEX_HOME="$HOME/.codex-cloud-account2" "$HOME/.local/bin/codex" login --device-auth
CODEX_HOME="$HOME/.codex-cloud-account3" "$HOME/.local/bin/codex" login --device-auth
```

Create the registry on first setup. If it already exists, add the two entries to
its existing JSON array.

```sh
config_dir="${XDG_CONFIG_HOME:-$HOME/.config}/agent-herder"
install -d -m 700 "$config_dir"
(
  set -C
  umask 077
  python3 -c 'import json, sys; print(json.dumps([{"name": "account2", "codexHome": sys.argv[1]}, {"name": "account3", "codexHome": sys.argv[2]}], indent=2))' \
    "$HOME/.codex-cloud-account2" "$HOME/.codex-cloud-account3" \
    > "$config_dir/codex-cloud-accounts.json"
)
```

Call `list_codex_cloud_accounts` with `{}` to verify setup. It reports environment
counts and short account ID prefixes. A null count means discovery was
inconclusive. A zero count means the account reported no environments. The
inventory parser uses the Cloud diagnostics emitted by Codex CLI 0.170.

The default account uses `~/.codex`. Launch with `"account": "account2"` to
choose that profile explicitly. Automatic selection tries known matches in
registry order, with the default first, and considers unknown matches if there
are no confirmed matches. A definite quota or capacity rejection can advance
to the next confirmed match. A lost or ambiguous submission acknowledgement
does not trigger another submission. Existing jobs retain the original profile
path across restarts, so keep that directory available while its tasks run.
