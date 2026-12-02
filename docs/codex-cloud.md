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

Supply `envId` to choose an environment directly or when a repository has multiple environments. Repository lookup uses the authenticated Codex Cloud environment endpoint. If lookup returns no match or is unavailable, the official CLI tries the supplied repository or environment name. Omit `branch` for `main` or set it to the target branch. `attempts` is optional and defaults to one.

The launch response gives the task ID and URL. Once tracked, the task survives an owner restart. Herder backs off on inconclusive polls and resumes polling the same task. Terminal callbacks use the existing Claude Web completion outbox and include the task URL and available diff or PR information.

If submission is unconfirmed, check `codex cloud list --json` before submitting again. The existing Claude CLI callback transport cannot reconcile a remote send that succeeded but lost its acknowledgement. Confirmed receipts suppress later sends.
