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

## Import accounts from OmniRoute

On the machine running OmniRoute and the native MCP, import the desired account
through OmniRoute's authenticated Codex auth export. The importer skips the
default account, preserves existing CLI auth files, and registers the account
in `codex-cloud-accounts.json`.

```sh
node --env-file="$HOME/.omniroute/.env" scripts/import-omniroute-codex-cloud.mjs b11f7b1c
```

Omit the account prefix to import all active Codex OAuth accounts other than
the default. OmniRoute manages its own stored login. Import creates a separate
CLI profile, and subsequent runs preserve any refresh performed by that CLI.

Call `list_codex_cloud_accounts` with `{}` to verify setup. It reports environment
counts and short account ID prefixes. A null count means discovery was
inconclusive. A zero count means the account reported no environments. The
inventory parser uses the Cloud diagnostics emitted by Codex CLI 0.170.

The default account uses `~/.codex`. Launch with `"account": "b11f7b1c"` to
choose that profile explicitly. Automatic selection tries known matches in
registry order, with the default first. If no existing match can run the
task, Herder checks the GitHub installation, creates a private environment
with default settings for the exact repo, and submits there. It reports
connector errors and continues to the next account during automatic selection.
Connect GitHub once in ChatGPT for each Cloud account and grant the Codex app
access to the target repository. An account with “GitHub connection not found
for user” is skipped for automatic repository provisioning. A definite quota or
capacity rejection can advance to the next confirmed match. A lost or ambiguous submission acknowledgement
does not trigger another submission. Existing jobs retain the original profile
path across restarts, so keep that directory available while its tasks run.
