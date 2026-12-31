# The plugin for Codex and Claude Code

`plugins/agent-herder` hands three events of a session to the herder that runs on the same machine
(`agent-herder.service` of the user): it starts that herder's program as `herder-http --hook` and passes the
harness's JSON on. Without herder it says nothing and never stands in the way. A call takes about 13 ms besides
what herder does with it (server-100, 28.12.2026). `application/harness_hook.rs` decides what to answer:

- `Stop`: a session that still has an item in work is asked once whether it is finished or what it waits for
  ([coordination](system/coordination.md));
- `PostToolUse`: a key in what a tool prints (`sk-…`, `ghp_…`, a private key, `Bearer …`) becomes the mark
  `<secret:found-KIND-ID>`;
- `PreToolUse`: in a command, and in arguments beside a file path, the mark becomes the key again. A mark nobody
  knows never reaches a file. Anywhere else, such as in a letter, a mark stays a mark.

## Keys in what a tool prints

The shapes are a copy of BezHands' `found_key_shapes.json`; change them there. The keys behind the marks lie in
`$XDG_RUNTIME_DIR/agent-herder-found-keys.json`: in memory, for this user only, gone after a restart of the machine.
Then a tool call with an old mark is refused and says to read the place again. In doubt the text stays visible.

Herder's `session_messages` read and `session_export` native snapshot also use this store. The
archived file, inline bytes, digest and archive checksum describe the masked snapshot, not the
original transcript. If the mark store is unavailable, these reads still hide recognized keys,
but without a mark that works in commands; retry after restoring `$XDG_RUNTIME_DIR`.

OpenCode 2 has a plugin of its own, one file without anything around it: copy
`integrations/opencode/agent-herder-keys.js` to `~/.config/opencode/plugins/`. It asks the running herder the same
questions and hides keys in failed calls and in scripts of code mode too. The path of the
file under `plugins` in `opencode.json` is not enough: a configured path must be a directory. OpenCode 1 is not covered.

Checked 28.12.2026 on Codex 0.170 and 0.180, Claude Code 2.1.358 and OpenCode 2.6.7 with a made-up model behind them.
What the harnesses do not allow:

- Claude Code: a hook cannot change the result of a command that **failed**, so a key printed by it is visible.
- Claude Code compares `old_string` of `Edit` with the file before the hook runs, so an edit of the very line with the
  mark is refused. A command, `Write`, or a mark in `new_string` alone works.
- Codex hides a result everywhere only by `decision: "block"` with a reason; `continue: false` leaves it visible inside
  a script of code mode. So a result with a hidden key comes without its exit code, and in such a script the call throws an
  error that holds the text. The text says that the call has run.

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
