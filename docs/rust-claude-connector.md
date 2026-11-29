# Claude connector wire contract

## What the evidence establishes

The TypeScript daemon builds an SDK McpServer and registers tools with input
schemas and handlers. Its HTTP route serves /mcp with the SDK stateless legacy
handler. Local launch can select stdio. The SDK handles protocol negotiation
and tools/list, then dispatches tools/call to the registered handler.
See src/index.ts:894, src/index.ts:1511, src/web/server.ts:1040 and
src/web/server.ts:3186. The client must discover the projected tool names and
schemas. TS list_agents returns content and structuredContent. Its description
distinguishes historical browsing from current inventory (src/mcp/session-tools.ts:483).
TS deliver accepts legacy session arguments as well as the addressed envelope
(src/mcp/session-tools.ts:924).

The compatibility decision records 2025-06-18 observed with **Codex**.
Neither that decision nor the audit contains a production Claude handshake.
For remote Claude the transport to exercise is Streamable HTTP. For local
Claude Code the contract below exercises newline-delimited JSON-RPC on stdio.
It establishes compatibility with this wire sequence. Actual revision, order
of calls and tool selection by a particular Claude build require a capture
from that client. Native names and arguments differ from the legacy TS catalog.
For example, a caller hard-coding list_agents must adopt sessions.list.

## Local wire sequence

1. Send initialize with protocolVersion 2025-06-18, capabilities and clientInfo.
   The edge returns that revision, serverInfo and tools capabilities. Send
   notifications/initialized without an id. The edge's separate native client
   requires 2026-07-28 and advertises Tasks. See crates/herder-compat/src/main.rs:16
   and crates/herder-compat/src/edge.rs:72.
2. Follow tools/list until nextCursor is absent. Each inputSchema has an
   object root. Native action branches retain oneOf and reject extra fields.
   The native names are discover, sessions, session, create, deliver, resume,
   stop, search, export, automation, resource, configure, permission and
   human_request. The last page adds compat_task for Tasks, compat_skill for
   Skills and compat_changes for Resources according to upstream capabilities.
   The tested owner advertises only compat_task. See crates/herder-compat/src/edge.rs:30
   and crates/herder-compat/src/edge.rs:94.
3. Call tools/call with name and arguments. A cached client can call before
   listing. Read typed values from structuredContent and text from content.
   sessions.inventory reads opt-in native thread metadata and cannot register
   a session. sessions.list enumerates registered bindings. Read the returned
   session_ref with session.messages. See crates/herder/src/mcp/catalog.rs:112
   and crates/herder/src/bin/herder_native_stdio/owner_launch.rs:230.
4. A domain refusal is a successful RPC carrying isError=true and a code
   and effect in structuredContent. An unknown delivery target returns
   session_grant_required with effect none. Invalid helper arguments can yield
   JSON-RPC invalid params. Native RPC failures are translated to an internal
   error with a receipt reconciliation instruction. See crates/herder-compat/src/edge.rs:137
   and crates/herder/src/application/scoped_stop/mcp_deliver.rs:332.
5. A long call with a stable request_key can return native_task=true,
   status=working and an opaque task_ref. Call compat_task with action=get
   and the exact ref. Check both status and the nested result.isError and
   structuredContent. A completed task can carry a failed operation.
   The translator has no durable job store. See crates/herder-compat/src/edge.rs:139.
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
See crates/herder/src/adapters/ahap_opencode.rs:360 and :795, and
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
