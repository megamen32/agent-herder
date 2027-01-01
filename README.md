# BezHarness

[Русский](README.ru.md) · [简体中文](README.zh.md)

BezHarness (formerly **Agent Herder**) helps developers who run AI coding agents turn a goal into tasks, delegate tasks to cost-effective models that can handle them, and see what needs their attention in one web console.

<img src="docs/assets/readme-hero.png" width="800" alt="BezHarness web console showing fictional projects and coding sessions">

## Install

On your own Ubuntu x86_64 machine with `curl` and Python 3:

```sh
curl -fsSL https://github.com/megamen32/agent-herder/releases/download/dev/install.sh | sh -s -- --channel dev --start-local
```

Open the local address it prints. No harness is needed to open the console; any one supported harness is enough to start working with agents.

If the cabinet starts without a harness, install Codex later, stop the cabinet, and run the command again with `codex` on `PATH` or `AGENT_HERDER_CODEX_EXECUTABLE` set. Herder creates a separate Codex profile on the existing authority and keeps the core profile and state. An existing Codex profile remains in use and unchanged; trying to start an already-running cabinet does not restart it.

Keep local mode on a single-user machine; never expose its port.

With notifications configured, questions and completion notices can reach your phone or computer.

## Advanced

**Get to work**
- [Connect your first harness](docs/local-install.md#connect-a-harness)
- [A short guide to BezHarness](docs/guide.md) · [Tool overview (Russian)](docs/overview.md)
- [Shared goals and task lists](docs/goal-tree.md) · [Model routing](docs/system/models-and-routing.md)
- [Autopilot](docs/autopilot.md) · [Questions](docs/system/human-requests.md) · [Completion notices](docs/owner-notices.md)

**Set up and maintain**
- [Install without starting, update, or troubleshoot](docs/local-install.md)
- [Build from source or use a custom profile](docs/local-install.md#build-from-source)
- [Use MCP and configure HTTP access](docs/local-install.md#mcp-and-http-access)
- [Release channels](docs/release-channels.md) · [Run on multiple machines](docs/harness-mesh.md)
