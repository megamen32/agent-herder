# The plugin for Codex and Claude Code

`plugins/agent-herder` hands three events of a session to the herder that runs on the same machine
(`agent-herder.service` of the user): it starts that herder's program as `herder-http --hook` and passes the
harness's JSON on. Without herder it says nothing and never stands in the way. A call takes about 13 ms besides
what herder does with it (server-100, 28.12.2026). `application/harness_hook.rs` decides what to answer:

- `Stop`: a session that still has an item in work is asked once whether it is finished or what it waits for
  ([coordination](system/coordination.md));
- `PreToolUse`, `PostToolUse`: nothing yet. They are declared from the first version because a later addition would
  switch every hook of the plugin off in Codex until it is confirmed again. They are meant for hiding keys in what a
  tool prints.

## Install

```sh
codex plugin marketplace add megamen32/agent-herder
codex plugin add agent-herder@agent-herder

claude plugin marketplace add megamen32/agent-herder
claude plugin install agent-herder@agent-herder
```

| | After installing | After an update of the plugin |
|---|---|---|
| Codex | confirm the hooks once in `/hooks`; they do not run before | confirm them again: any changed file, even the version number, takes the confirmation away |
| Claude Code | works from the next session | works |

So the plugin holds only what never needs to change. The answers live in herder and come with its rollout,
without a new confirmation. Do not put anything into the plugin that changes often, skills included. An administrator
of a machine can spare its users the confirmation with managed hooks in Codex's `requirements.toml`.

## Why it is built this way (checked 28.12.2026)

- [Agent Plugins](https://agent-plugins.org/specification) 1.1 standardises hooks, but Codex 0.170 and 0.180 refuse a
  root `plugin.json` of 1.1, and with a root manifest of 1.0 Codex 0.170 loads no hooks at all. Both load
  `.codex-plugin/plugin.json` with `hooks/hooks.json`, and Claude Code loads the same hook file beside
  `.claude-plugin/plugin.json`. When Codex accepts 1.1, one root manifest can replace the two.
- No MCP server inside. The address and the sign-in belong to the machine, and Claude Code
  [prefers a plugin's server](https://code.claude.com/docs/en/mcp.md) to a claude.ai connector with the same address:
  a server without a sign-in would hide the one that works.
- No skills inside: every edit of a skill would switch the hooks off in Codex until somebody confirms them again.
