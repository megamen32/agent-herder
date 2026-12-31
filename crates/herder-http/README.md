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

### Adapter declarations and local compatibility settings

The fleet directory and named-create route use capabilities from the verified
owner. A harness ID is an address, not proof of a capability. Local bindings
that predate AHAP initialize use declarations from the adapter layer. A label,
legacy URL, or ID carried on an existing wire protocol is not an entitlement.

When updating a standalone \`--isolated-adapter-profile\` or
\`--production-adapter-profile\`, set \`adapter_backend\` explicitly. For a profile
that previously sent messages, set \`native_receipt_backends\` to the verified
backends (for example \`["ts","rust"]\`). With no declaration the profile stays
read-only: a generic \`sendMessage\` method is not enough for this lease handoff's
native admission receipt. If the adapter also reports an equivalent idle status
under another name, provision it explicitly as \`idle_status\`.

Optional HTTP compatibility settings:

- \`AGENT_HERDER_AUTOPILOT_POLICY_HARNESS\` and
  \`AGENT_HERDER_AUTOPILOT_POLICY_INGRESS\`: map the old policy format to the stop
  ingress in this deployment. Leave both unset for the old mapping. These
  settings affect the HTTP policy editor, not the runner's authority.
- \`AGENT_HERDER_WEB_QUESTION_SOURCE\`: the legacy web inbox's registered host
  or instance ID. It must still declare web inventory.
- \`AGENT_HERDER_PLUGIN_PARSER_HARNESS\`: associate the optional packaged plugin
  timeout parser with its configured harness (existing MiniMax Code installs
  can set this to \`minimax-code\`).
- \`NOTICEPLACE_HEALTH_EXECUTION_PROFILE\`: optional JSON object (keys
  \`runtime\`, \`provider\`, \`model\`, \`reasoning\`, and optionally
  \`requireSourceHost\`). It validates diagnostic requests only; the Rust HTTP
  endpoint does not admit a remediation launch without the incident authority.

To check the real subprocess path in an isolated cabinet on a Rust test
machine, run:

\`\`\`sh
cargo test --locked --manifest-path crates/herder-http/Cargo.toml --test two_machines unrecognised_ahap_adapter_starts_lists_and_replies_over_http
\`\`\`
