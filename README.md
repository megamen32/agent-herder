# BezHarness

[Русский](README.ru.md) · [简体中文](README.zh.md)

Formerly **Agent Herder**. The repository and CLI are still named `agent-herder`.

See which coding sessions need attention and inspect their progress from one web console or MCP client. Building from source requires Git, Rust via rustup, Node.js 22.12+ and npm.

```mermaid
flowchart LR
  A["Coding sessions"] --> B["BezHarness"] --> C["Web console or MCP"]
```

**Start here:** [Herder in three pages](docs/guide.md) ([по-русски](docs/guide.ru.md)). Every tool by group: [overview (Russian)](docs/overview.md).

## Install

Linux x86_64 (glibc 2.35+), no Docker or local build required. Install the latest fully checked development archive from GitHub Releases:

```sh
curl -fsSL https://github.com/megamen32/agent-herder/releases/download/dev/install.sh | sh -s -- --channel dev
```

With Python 3 installed, install and start your own private local cabinet in one command:

```sh
curl -fsSL https://github.com/megamen32/agent-herder/releases/download/dev/install.sh | sh -s -- --channel dev --start-local
```

This creates a protected owner profile, waits for `/health`, and displays the loopback address. The cabinet starts without any harness if Codex isn't installed. To connect Codex later, stop the cabinet and run the same command with `codex` on `PATH` or `AGENT_HERDER_CODEX_EXECUTABLE` set to its executable. Follow the printed login command if needed. Keep the terminal open; Ctrl-C stops only this cabinet. Local processes on this machine can act as the owner; do not expose this port or use this mode on a shared host. Re-run to update; existing profile/state are preserved, and a running cabinet is not restarted. For the stable release channel, see [release channels](docs/release-channels.md).

### Build from source

```sh
git clone https://github.com/megamen32/agent-herder.git
cd agent-herder
npm ci
npm run build
```

## First use from source or with a custom owner profile

Follow the [isolated setup](docs/dev-instance.md) to provision a separate owner profile, state and lease directory. Replace the sample path below with your protected profile.

```sh
npm start -- --trusted-owner-profile /protected/owner.json --listen 127.0.0.1:18787 --web-root dist/web-static
```

Open `http://127.0.0.1:18787/` to view sessions. A fresh profile can be empty. Connect your MCP client to `/mcp` on the same host and request `tools/list`. [HTTP authentication](docs/rust-http-auth.md) · [Autopilot](docs/autopilot.md)
