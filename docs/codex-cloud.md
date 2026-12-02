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

## Generic environments

Use `mode: "generic"` and pass the target `repo`, `host`, and `path` when known.
The target checkout can live on a fleet host and can differ from the Cloud
environment's anchor repository. Herder prompts Codex to work through GPTAdmin
and report what it changed and verified. The final report goes to the same Claude
Web parent, even for tasks that produce no Cloud diff.

On the Herder host, stage the GPTAdmin configuration already used by local Codex:

```sh
python3.11 scripts/configure-codex-cloud-gptadmin.py
```

Herder creates one private `agent-herder-generic-v2` environment per account as
needed. The task preamble installs the client at `/tmp/herder-gptadmin/client.py`
inside the running task. Codex Cloud removes setup secrets before agent
execution, so the endpoint and bearer use agent-phase environment variables.
Keep this environment private. The client reports missing variable names
without printing their values.

Repository mode tries a generic environment on the same account after a
definitive repository-environment rejection. Herder first tries to create
the generic environment without a repository. If the backend requires an
anchor, the account needs an accessible GitHub repository. Unconfirmed
submissions still stop without replay.
