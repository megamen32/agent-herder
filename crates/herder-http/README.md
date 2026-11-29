# Rust HTTP transport

See [Serving and authentication](../../docs/rust-http-auth.md) for the one-owner launcher, configuration, nginx examples and panel support.

## Legacy embedded authority transport

The separate library router accepts an injected authority and application.
`authority_channel::AuthorityChannel` is an adapter for an already-connected
UnixStream that the embedding owner has authenticated and exclusively owns.
The constructor does not establish peer identity; using an arbitrary connected
socket, a same-UID peer, client-provided fd or a path alone would be unsafe.
The unconfigured launcher intentionally does not instantiate this adapter.
Each call sends a big-endian 32-bit length and UTF-8 JSON with `version:1`,
`bearer`, `issuer`, `audience`, and `required_scope`. The issuer replies with
the same framing and either `version:1,status:denied`, or `version:1`,
`status:verified`, `subject`, `issuer`, `audience`, `scopes`, `expires_at_ms`.
Frames are capped at 16 KiB and bearer values at 4096 bytes. Requests serialize;
timeout, cancellation, malformed frames and disconnect close/quarantine the
channel. A trusted owner must authenticate and install a new connection to
recover. There is no automatic reconnect, token cache, retry or token store.
This is a proposed protocol, not an agreed issuer seam.

Run the isolated integration test with explicit paths:

```
HERDER_OAUTH_STORE_MODULE=/absolute/path/to/dist/mcp/oauth-token-store.js \
HERDER_TEST_OPENCODE_BIN=/absolute/path/to/opencode \
cargo test --manifest-path crates/herder-http/Cargo.toml --test live_oauth_http -- --ignored --nocapture
```

The test starts one isolated real McpOAuthTokenStore process and communicates
through private inherited pipes; it is a fixture, not a production IPC adapter.
It starts an isolated real OpenCode and tests an ordinary HTTP client against the
native `session/recent` application. It checks the exact target grant, rejects a
different target, then revokes with the same live store object. Repeating on the
same observed HTTP/1.1 TCP connection is denied before the now-stopped native
reader. A stalled authority and a killed authority also fail closed. The 2026
native lifecycle intentionally has no MCP session ID; no legacy session is
created or claimed. Output is an empty test conversation, not a message canary.
