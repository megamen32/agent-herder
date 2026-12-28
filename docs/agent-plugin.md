# The plugin for Codex and Claude Code

`plugins/agent-herder` adds one hook: at the end of a turn a session that still has an item in work is asked once
whether it is finished or what it waits for ([coordination](system/coordination.md)). The hook starts the program of
the herder that runs on the same machine (`agent-herder.service` of the user) as `herder-http --turn-end`. Without
herder it says nothing and never keeps a session from ending.

## Install

```sh
codex plugin marketplace add megamen32/agent-herder
codex plugin add agent-herder@agent-herder

claude plugin marketplace add megamen32/agent-herder
claude plugin install agent-herder@agent-herder
```

| | After installing | After an update of the plugin |
|---|---|---|
| Codex | confirm the hook once in `/hooks`; it does not run before | confirm it again: any changed file, even the version number, takes the confirmation away |
| Claude Code | works from the next session | works |

So the plugin holds only what never needs to change. The question itself lives in herder and comes with its rollout,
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
- No skills inside: every edit of a skill would switch the hook off in Codex until somebody confirms it again.
