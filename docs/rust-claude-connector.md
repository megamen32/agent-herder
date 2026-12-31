# Claude connector wire contract

## What the evidence establishes

The TypeScript daemon builds an SDK McpServer and registers tools with input
schemas and handlers. Its HTTP route serves /mcp with the SDK stateless legacy
handler. Local launch can select stdio. The SDK handles protocol negotiation and tools/list, then dispatches tools/call to the registered handler.
See src/index.ts:894, src/index.ts:1511, src/web/server.ts:1040 and
src/web/server.ts:3186. The client must discover the projected tool names and
schemas. TS list_agents returns content and structuredContent. Its description
distinguishes historical browsing from current inventory (src/mcp/session-tools.ts:483).
TS deliver accepts legacy session arguments as well as the addressed envelope
(src/mcp/session-tools.ts:924).

In an isolated HOME, stock Claude Code 2.1.202 (claude mcp list) sent
initialize offering 2025-11-25 with roots and elicitation, accepted 2025-06-18,
sent notifications/initialized and requested tools/list over stdio.
The command reported Connected. The black-box test replays this negotiation
and drives business calls. Remote claude.ai uses the HTTP connector; its
production handshake and tool selection were outside this run.
The Rust catalog exposes one flat tool per verb; legacy multiplexed names remain
compatibility aliases until 2027-01-07 and are absent from tools/list. A caller
must use the advertised flat name, such as session_list.

## Local wire sequence

1. Send initialize with the client’s preferred protocolVersion, capabilities and clientInfo.
   The edge returns 2025-06-18, serverInfo and tools capabilities. Send
   notifications/initialized without an id. The edge's separate native client
   requires 2026-07-28 and advertises Tasks. See crates/herder-compat/src/export_mesh.rs:23
   and crates/herder-compat/src/edge.rs:87.
2. Follow tools/list until nextCursor is absent. Each inputSchema has an
   object root. Flat schemas contain only the fields for one verb and reject
   extra fields; the legacy multiplexed names are not listed. Typical native
   names are discover_instances, session_list, session_status, session_create,
   deliver_message, session_resume, session_stop, search_sessions,
   session_export, watch_status, wait_register, resource_status, config_get,
   permission_get and human_request_get. The last page adds compat_task for
   Tasks, compat_skill for Skills and compat_changes for Resources according to
   upstream capabilities.
   The tested owner advertises only compat_task. See crates/herder-compat/src/edge.rs:40
   and crates/herder-compat/src/edge.rs:100.
3. Call tools/call with name and arguments. A cached client can call before
   listing. Read typed values from structuredContent and text from content.
   session_inventory reads opt-in native thread metadata and cannot register
   a session. session_list enumerates registered bindings. Read the returned
   session_ref with session_messages. See crates/herder/src/mcp/catalog.rs:116
   and crates/herder/src/bin/herder_native_stdio/owner_launch.rs:342.
4. A domain refusal is a successful RPC carrying isError=true and a code
   and effect in structuredContent. An unknown delivery target returns
   session_grant_required with effect none. Invalid helper arguments can yield
   JSON-RPC invalid params. Native RPC failures are translated to an internal
   error with a receipt reconciliation instruction. See crates/herder-compat/src/edge.rs:192
   and crates/herder/src/application/scoped_stop/mcp_deliver.rs:342.
5. A long call with a stable request_key can return native_task=true,
   status=working and an opaque task_ref. Call compat_task with action=get
   and the exact ref. Check both status and the nested result.isError and
   structuredContent. A completed task can carry a failed operation.
   The translator has no durable job store. See crates/herder-compat/src/edge.rs:193.
6. One local edge launches one native caller with operator-supplied profile
   argv. A known session ref still requires a grant. The fixture opens two
   profiles on one authority database and checks each owner's readback and
   the typed refusal for the other owner's binding. See acceptance/compat/README.md:8.

The audit's synthetic OpenCode peer advertised createSession but omitted init
and getSession. Rust requires both before calling a mutation. The peer also
returned an empty array for every post-initialize method. The adapter thus
returned DefinitelyNotSent before native create. The aggregate recorded
create_not_sent and effect none for both creation and prompt. A capable
synthetic Codex peer confirms both operations through the same translator.
See crates/herder/src/adapters/ahap_opencode.rs:364 and :799, and
crates/herder/src/application/scoped_stop/create_task.rs:170.

## Contract for the remote HTTP deployment

Deployment modes are local loopback-only none, forward-auth from a configured
trusted proxy, and oidc against an external authorization server. Public clients
need the OAuth discovery and challenge flow whether the proxy or Herder
implements the resource boundary. An SSO browser redirect alone is insufficient.
A forward-auth deployment must strip untrusted identity headers and accept its
identity assertion only from the configured proxy.

* On a protected request with missing or invalid credentials return HTTP 401
  with a WWW-Authenticate Bearer challenge identifying the RFC 9728
  resource_metadata URL. Serve protected resource metadata identifying the
  canonical MCP resource and its authorization_servers.
* The client discovers authorization server metadata and obtains an access
  token via authorization code with PKCE. Supply pre-registered client details
  or support dynamic client registration at the authorization server if the
  client needs it. DCR is conditional. Publish the appropriate registration
  endpoint when enabled.
* Request the canonical resource using the resource parameter (RFC 8707).
  Send Authorization: Bearer on **each** protected HTTP request, including
  discovery of tools, calls and task reads. Validate the issuer, expiry,
  intended audience and required scopes before dispatch. A token for a
  different resource must fail. Bind identity to the verified request.
  Insufficient scope uses HTTP 403. Keep access tokens out of URLs and logs.

References: [MCP authorization](https://modelcontextprotocol.io/specification/2025-06-18/basic/authorization),
[RFC 9728](https://www.rfc-editor.org/rfc/rfc9728),
[RFC 8707](https://www.rfc-editor.org/rfc/rfc8707).

## Existing Codex sessions

Call session_set_settings with a registered session_ref and settings.
Any combination of model, reasoningEffort and serviceTier is accepted. Example:

    {"session_ref":"<ref>","settings":{"reasoningEffort":"low"}}

The owner reads the exact thread, pages through its app-server model/list,
then uses thread/settings/update. An unsupported effort or tier returns
unsupported_effort / unsupported_service_tier with the rejected field and the
allowed values for the chosen instance and model. A successful response says “applies from the
next turn” and returns observed settings from thread/settings/updated. This operation sends no input and does not interrupt active work.

Pass the same settings object on session_create, deliver_message or an addressed
delivery. Each field uses its explicit caller value first, then the effective value on
the exact native session. Only a missing field uses the task policy. Thus a
thread at low remains at low on a classified edit, including after an external
change. A new thread without an effective effort uses the edit suggestion.
The delivery result and compat task handle include settingsDecision with
modelReason, effortReason and tierReason (caller, session-current or policy:<class>).
The durable request key includes the explicit settings in its payload binding.
A replay reads the original decision even after settings change.

To reproduce the stdio contract from the worktree, build herder-compat and
run the launcher integration test with HERDER_COMPAT_BINARY pointing to that
binary. Set HERDER_CONNECTOR_TRANSCRIPT to save the synthetic exchange.

    cargo build --locked --manifest-path crates/herder-compat/Cargo.toml --bin herder-compat
    cargo test --locked --manifest-path crates/herder/Cargo.toml --test launcher_scoped_profile claude_stdio_connector_contract -- --ignored

## Transcript export

Call session_export with session_ref. Optional hostId narrows owner selection. The launcher
can set HERDER_EXPORT_PEERS to a JSON map of host names to native stdio command
argument arrays (e.g. an operator-pinned SSH command per same-principal peer).
The edge discovers instances and resolves exact grants before exporting once.
An unreachable configured peer returns owner_unreachable and its host.
Codex reads its verified rollout; AHAP supplies native bytes and provenance.
Native OpenCode joins unchanged, cursor-verified API page bodies with a newline.
Each owner atomically replaces .agent-herder/transcripts/<harness>/<id>.jsonl
and its .manifest.json inside the profile workspace. Check source and complete.
The digest shows status, available task, recent user/assistant messages and
counts. Query adds BM25 excerpts with source lines, offsets and continuation.
maxTokens accepts 512–8192 (default 1500). Serialized UTF-8 bytes provide a
conservative token ceiling on the digest. Truncated text ends in …[truncated].
The handle includes host, absolute path, bytes, lines, SHA-256 and read hints.
Run handle.ref.arguments.code in GPTAdmin exec to index a bounded range and
obtain its caller-scoped source for mcp.content.read(source, chunk_id). Adjust
start/end for more lines. Set HERDER_GPTADMIN_FILE_TARGET on an owner whose
file-node ID differs from file:<host>. The hub issues operation IDs for expand.
Explicit inline=true is limited to 8192 bytes. inline_limit_exceeded carries
the completed file handle. An indexing failure preserves the owner archive.
