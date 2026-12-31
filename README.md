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

With Python 3 and the Codex CLI installed, install and start your own private local cabinet in one command:

```sh
curl -fsSL https://github.com/megamen32/agent-herder/releases/download/dev/install.sh | sh -s -- --channel dev --start-local
```

This creates a fresh protected owner authority and isolated Codex home, waits for the real /health endpoint and displays the loopback address. Keep the terminal open; Ctrl-C stops only this cabinet. Follow the printed Codex login command once if authentication is needed. Local processes on this machine can act as the owner; do not expose this port or use this mode on a shared host. Re-run to update; existing profile/state are preserved, and a running cabinet is not restarted. For the stable release channel, see [release channels](docs/release-channels.md).

Codex is not required for installation. To start the cabinet with a different
adapter, first provision its trusted owner profile, including an explicit
`owner.kind`, then pass the profile when starting the local cabinet:

```sh
export AGENT_HERDER_LOCAL_OWNER_PROFILE=/absolute/path/to/owner-profile.json
python3 ~/.local/share/agent-herder/current/start-local.py ~/.local/share/agent-herder
```

You can also pass the same environment variable to `install.sh --start-local`.
The launcher neither creates nor changes a default Codex profile in that mode.
Existing owner files without `kind` need an explicit value before upgrading;
use the adapter that already owns the profile, not the name of the machine.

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
