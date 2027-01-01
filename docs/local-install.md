# Local installation and first use

BezHarness was formerly named Agent Herder. The repository and CLI are still named
`agent-herder`. The [README](../README.md#install) starts a private local console from
the dev release. The Linux x86_64 archive requires glibc 2.35 or later; there is no
Docker or local build requirement. The local launcher also needs Python 3.

**Use local mode only on a single-user machine.** The console listens on loopback,
but other local processes can act as the owner. Do not expose or proxy its port.
For other setups, see [HTTP authentication](rust-http-auth.md).

## Start, update, and troubleshoot

The launcher creates a protected local owner profile and waits for `/health`
before printing the URL. Open that URL in your browser and keep the terminal open.
Ctrl-C stops this console. A fresh profile can have an empty chat list.

Run the same command to update and start again. Your profile and state are kept
outside the release directory. A running console is not restarted; stop it first
if you want to use an updated release. If the default port (18787) is occupied,
set `AGENT_HERDER_LOCAL_PORT` in your shell before retrying. If startup fails,
check the path to the startup log printed by the launcher.

## Install without starting

To download the current dev archive without starting the console, omit `--start-local`:

```sh
curl -fsSL https://github.com/megamen32/agent-herder/releases/download/dev/install.sh | sh -s -- --channel dev
```

See [release channels](release-channels.md) for stable releases and rollback.

## Connect a harness

The local console, shared lists, mail and workflows do not require a harness.
Without one, the console reports it as not installed. To run sessions, connect
just the supported agent runtime you want to use; Codex is not required.
With Codex on `PATH`, the local launcher can select it and print the one-time
login command. A new profile uses your personal Codex home for login and history.

For another supported local harness, install its executable first and set
`AGENT_HERDER_HARNESS` to its runtime name before the first launch (for example,
`opencode`). If it is not on `PATH`, set `AGENT_HERDER_HARNESS_EXECUTABLE` to
its absolute path. The launcher preserves an existing profile rather than
overwriting its harness selection. A harness that needs a server address, a browser
account, or AHAP settings still needs a protected profile. See the
[isolated setup](dev-instance.md) and the [adapter protocol](external-adapter-protocol.md).
To view sessions on other machines, see [fleet routing](system/fleet-routing.md).

## Compile workflows

Workflow compilation uses Node.js and TypeScript, not a harness. Set
`AGENT_HERDER_TYPESCRIPT_MODULE` to the absolute path to
`typescript/lib/typescript.js`. See [workflow execution](workflow-native-exec.md).

## Build from source

You need Git, Rust via rustup, Node.js 22.12+ and npm:

```sh
git clone https://github.com/megamen32/agent-herder.git
cd agent-herder
npm ci
npm run build
```

## Use a custom owner profile

Follow the [isolated setup](dev-instance.md) to create a separate trusted owner
profile with explicit `owner.kind`, state directory and lease directory. For an
installed local console, pass the protected profile before starting it:

```sh
export AGENT_HERDER_LOCAL_OWNER_PROFILE=/absolute/path/to/owner-profile.json
python3 ~/.local/share/agent-herder/current/start-local.py ~/.local/share/agent-herder
```

The same environment variable works with `install.sh --start-local`. In this mode
the launcher neither creates nor changes a default Codex profile. Existing owner
files without `kind` need an explicit value before upgrading; use the adapter
that already owns the profile, not the name of the machine.

For a source checkout, replace the sample path with your protected profile:

```sh
npm start -- --trusted-owner-profile /protected/owner.json --listen 127.0.0.1:18787 --web-root dist/web-static
```

Open `http://127.0.0.1:18787/` to view sessions.

## MCP and HTTP access

Point your MCP client to `/mcp` on the same host and request `tools/list`.
See [HTTP authentication](rust-http-auth.md) and the [tool overview](overview.md).
