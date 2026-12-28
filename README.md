# BezHarness

[Русский](README.ru.md) · [简体中文](README.zh.md)

Formerly **Agent Herder**. The repository and CLI are still named `agent-herder`.

See which coding sessions need attention and inspect their progress from one web console or MCP client. Building from source requires Git, Rust via rustup, Node.js 22.12+ and npm.

```mermaid
flowchart LR
  A["Coding sessions"] --> B["BezHarness"] --> C["Web console or MCP"]
```

[Everything it does, on one page (Russian)](docs/overview.md)

## Install

```sh
git clone https://github.com/megamen32/agent-herder.git
cd agent-herder
npm ci
npm run build
```

## First use

Follow the [isolated setup](docs/dev-instance.md) to provision a separate owner profile, state and lease directory. Replace the sample path below with your protected profile.

```sh
npm start -- --trusted-owner-profile /protected/owner.json --listen 127.0.0.1:18787 --web-root dist/web-static
```

Open `http://127.0.0.1:18787/` to view sessions. A fresh profile can be empty. Connect your MCP client to `/mcp` on the same host and request `tools/list`. [HTTP authentication](docs/rust-http-auth.md) · [Autopilot](docs/autopilot.md)
