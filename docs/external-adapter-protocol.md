# External Adapter Protocol (AHAP) — v0.1

**Status:** AHAP v0.1 interface; legacy and MCP wire forms during migration.
**Goal:** share one typed harness interface across adapters in any language.
AHAP defines methods, effects, events and capabilities; it is not a transport.

In the legacy TS deployment the supervisor owns
the registry, the event bus, the MCP/HTTP control plane, the autopilot
loop and the human-request notice bridge. Heavy per-harness bridge code
(talks to a native binary, parses 200 KB of native protocol state, etc.)
moves into a separate subprocess.

This is the same shape as the existing `AcpAdapter` and `CodexAppServerAdapter`,
but the protocol is general: any language can implement it.

## MCP binding and migration verdict

**Verdict: MCP only for the target wire.** Keep AHAP as the interface. Audited
against the current [MCP 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28)
revision (not the draft). No public AHAP information requires a separate
framing protocol. This is a migration verdict, not a claim that the old
wire has already been retired. The first slice is a single OpenCode
adapter process, with `AHAP_WIRE=mcp` in its configured environment; an
ordinary MCP client launches the same binary with that setting. Leave other
profiles unchanged. Switch each only once its own effects and receipts work;
delete the old framing and `herder_ahap_mcp` after its last consumers (including
`--contract` schema export) have migrated.

Each method in [the table](#methods-harnessadapter) is a standard
[`tools/call`](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)
of the listed name. `arguments` is the AHAP parameter object and
`structuredContent` is the exact AHAP result, including arrays, scalars and
explicit null. `tools/list` publishes the contract's `inputSchema` and
`outputSchema` for the supported subset only; no `instance_id` wrapper in a
per-instance server. Success uses `resultType: "complete"` and `content: []`;
clients must consume structured output. Errors and admission receipts are
different: a successful MCP exchange with `{ok:false}` can be a valid AHAP
receipt and must not be relabelled as a transport error.

| AHAP surface | MCP form or boundary |
|---|---|
| `initialize` (including `ahapVersion`, instance harness, name, optional extensions) | `ahap_describe` checks the same AHAP version and harness and returns the full manifest; it is not legacy MCP `initialize`. Optional `server/discover` declares MCP version and `tools`, independently of AHAP. The client verifies the harness and dispatches only declared methods. No fallback negotiation for possibly sent calls. |
| `init` and `shutdown` | `ahap_init` initializes the provider when declared; client calls it once. In stdio the client closes stdin and owns the child's lifetime. There is deliberately no in-band MCP tool that shuts down a shared or remote MCP server. |
| `deliveryModes`, `singleTurn`, `nativeProtocol`, start/continuation, `quota*`, concurrency, `stopHook`, `browserFeatures`, UI handoff, registry archive, attachment and other launcher/control flags | Same AHAP `capabilities` object in `ahap_describe`; never infer a permission, lifecycle hook, account, stop scope, or delivery mode from MCP transport capabilities. `registryArchive` is host-local; `stopHook.ingressId` is not an MCP route. |
| MCP attachment and skill **management** (`extensions`, `listExtensions`, `applyExtension`, `applySkillSwitch`) | AHAP manifest and contract tools in the method table. The advertised `stdio`/`http` there describes a server attached **to the harness**, not the adapter's own wire. Scope, actions, login and no-secret projection are unchanged. |
| ChatGPT `chatgptBinding`, signed owner inputs, exact-session `sessionAttachmentDeliveryV1`, `createInsideSession`, provider-specific options | Namespaced/AHAP capability and existing typed options/results, e.g. `ahap_get_session` with `attachmentDeliveryOnly`; do not move signed or privileged inputs to public tools or reinterpret ChatGPT bindings as transport identifiers. These profiles are not moved in this PR. |
| `accountSync` heartbeat and private native Claude `herder.private.claude.questions.{list,answer,receipt}` / `human_question.invalidated` | Not public contract methods. No public equivalents in this implementation. Keep the existing private runner for now; a later migration needs authenticated owner-only MCP operations and a scoped invalidation stream, preserving the existing binding, not exposing these through `tools/list` of a public process. |
| Subscribe, poll and every `HarnessEvent` | `ahap_subscribe_events`, then `ahap_poll_events` drains the same ordered `EventBatch` with its loss counter. See the [event table](#events-notifications). Subscribe again after reconnect; do not auto-replay a drain with an ambiguous outcome. Events report harness lifecycle; cancelling a `tools/call` is not `stopSession` or `cancelTurn`. |
| Unsolicited raw `event` push | No standard arbitrary AHAP notification in modern stdio or Streamable HTTP. Poll delivers the same event DTOs, not the same latency or delivery timing; this slice does not replace existing push consumers. For push, use scoped [`subscriptions/listen`](https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/subscriptions) resource-update notifications as a drain signal (the batch carries the data), or specify a negotiated extension. Do not send an unsolicited notification or mislabel events as request-scoped progress. Retain the old push path until its real consumers are proven on MCP. |
| 4 MiB including LF; 4096-byte local nonempty string request ID; no batches; event queue 256 items / 2 MiB serialized payload budget | Keep the local bounds and exact request ID echo. MCP stdio already uses newline-delimited JSON-RPC. The 4 MiB cap measures the **MCP** envelope, which leaves slightly less room for data. Oversize replies or lost batches are not evidence of non-admission. No claim these are MCP-wide maxima. Other limits (`limit`, cursor, bounded history, attachments, skill batches) remain AHAP application rules in the DTOs. |
| Runner replacement / timeout / rollback | Host supervision, not a tool: open another process and verify its `ahap_describe`, retain the method superset and frozen capabilities, drain old calls, close its stdin and retire its owned process group before publishing the replacement. Preserve lazy init, rollback, writer-lease and zero-bytes-written retry rules. A new endpoint or HTTP reconnect does not carry an old receipt or authorize replay. |

The binding here is [stdio](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/stdio);
each request carries `_meta["io.modelcontextprotocol/protocolVersion"] = "2026-07-28"`
and an `io.modelcontextprotocol/clientCapabilities` object. An ordinary
client can call `server/discover`, `tools/list`, then `ahap_init`
and an advertised tool without herder or the bridge. Legacy handshake-based
MCP clients are not supported by this slice. The same interface can run over
[Streamable HTTP](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http)
with its HTTP headers, authorization and request-bound streams; this PR does
not add an HTTP endpoint. Process-local event queues would need an explicit
per-subscriber scope on that transport.

### Acceptance of the OpenCode slice

The `ahap_opencode_lifecycle` test exercises the shipped adapter binary
against a loopback OpenCode API fixture: a normal MCP client discovers and
initializes it; herder's runner submits a turn, drains its completion, submits
another turn, stops it, and drains its terminal event. This does not substitute
for a model turn on the real harness. On an allowed build machine, start a
dedicated OpenCode server with a test model, private home and no production
workspace, then run:

```sh
AHAP_MCP_LIVE_OPENCODE_URL=http://127.0.0.1:PORT \
AHAP_MCP_LIVE_OPENCODE_MODEL=provider/model \
AHAP_MCP_LIVE_OPENCODE_PASSWORD=… \
cargo test --locked --manifest-path crates/herder/Cargo.toml \
  --test ahap_opencode_lifecycle mcp_stdio_live_opencode -- --ignored --nocapture
```

A real `opencode serve` always requires its password and generates one when
none is set: start it with an `OPENCODE_SERVER_PASSWORD` of your choice and
pass the same value as `AHAP_MCP_LIVE_OPENCODE_PASSWORD`, which the test
forwards to the adapter. Omit it only for a server without authentication.

Save both terminal events and the interrupt acknowledgement; the test does
not accept an idle row, timeout, or stop receipt alone as turn-end evidence.

Live acceptance, 31 December 2026, server-100: `opencode` v2.6.7 on
`127.0.0.1:14897` with a private home and the free model
`opencode/deepseek-v4.1-flash-free`. An independent MCP client discovered and
initialized the adapter; herder's own client, with no bridge, created a
session, one turn ended with `turn.completed`, a second turn was stopped
(`nativeInterrupt: acknowledged`) and ended with `turn.failed`. Nothing was
lost against the legacy wire, so this adapter's target wire is MCP only.

## Legacy AHAP transport

- One subprocess per instance. Requests on stdin, responses and events on
  stdout, diagnostics on stderr. No batches or reverse requests.
- One UTF-8 JSON-RPC 2.0 object per LF-terminated line, at most 4 MiB including
  LF. Echo the ID unchanged (string or integer; Rust sends unsigned integers).
  Exactly one of `result` (including explicit null) and `error` is present.
  Wrong IDs, malformed frames and EOF invalidate the connection.

## Message envelope

```jsonc
// Request (supervisor -> adapter)
{"jsonrpc":"2.0","id":"req_1","method":"listSessions","params":{"options":{}}}

// Response (adapter -> supervisor)
{"jsonrpc":"2.0","id":"req_1","result":[...]}

// Error response
{"jsonrpc":"2.0","id":"req_1","error":{"code":-32601,"message":"not implemented"}}

// Notification (adapter -> supervisor, no id)
{"jsonrpc":"2.0","method":"event","params":{"kind":"permission.requested","harness":"echo","data":{...}}}
```

## Lifecycle

1. Supervisor spawns the adapter subprocess with env:
   - `AHAP_VERSION=0.1`
   - `AHAP_HARNESS=<harness-id>` (e.g. `chatgpt`, `zai`, `codex`, …)
   - `AHAP_ROLE=adapter`
   - `AGENT_HERDER_AUTOPILOT_STATE_DIR=<dir>` (for any durable state the
     adapter wants to read/write next to the supervisor's state).
2. Adapter reads `initialize` request first and replies with its
   capabilities (which HarnessAdapter methods it actually implements).
3. Supervisor caches the capability set and only calls methods the adapter
   declared. Unsupported methods return error code `-32601` and the
   supervisor falls back to the same path as when an in-process adapter
   leaves a method `undefined`.
4. Adapter may emit `event` notifications at any time; the supervisor
   forwards them as `HarnessEvent` into its bus.
5. Reply to `shutdown({})` with null, release listeners and exit. Also handle
   EOF/termination: clients may close without a graceful shutdown RPC.

### Replacing a runner

A runner process can be replaced without restarting herder. The new process
gets the same config with only the executable and args changed, and must
answer `initialize` within 7 s (or the config timeout, if shorter). Then:

1. The new runner must keep every method the old one advertised, and the
   values herder reads once per owner must not change: `deliveryModes`,
   `nativeProtocol`, `nativeStartAdmission`, `nativeAutomaticContinuation`,
   `browserFeatures.guardedRecovery`. Other capabilities may be added or
   changed. A mismatch keeps the old runner and reports the method or key.
2. The swap waits up to the caller's patience for a call in flight, which
   finishes on the old runner. Reads that may overtake a call wait during the
   swap; reads already on the old side get 5 s to finish.
3. The old runner is retired before the new one gets any other call: stdin is
   closed (EOF), it has 10 s to exit, then its own process group is killed.
4. If the old runner had completed `init`, the new one runs `init` now. If that
   fails, the new runner is killed and the old config is started again.
   Otherwise `init` stays pending on the new runner, as with lazy init.

A runner that cannot be retired leaves the old state marked for restart: the
next read starts the old config again. Mutations are refused until then.

## Updating an adapter without restarting herder

`herder-http --owner-profile-list PATH` (optional, once) watches a list file:
`{"version":1,"profiles":["/abs/profile-a.json", ...]}`. Every 3 seconds herder
stats the list and the listed profiles and reads them again only when one
changed. Each listed profile passes the checks of a `--trusted-owner-profile`
file (owner uid, no group or other bits, no symlink, safe parents, at most
64 KiB). A listed profile replaces the argument profile of the same instance;
other listed profiles are added. A broken list or profile is logged and the
rest keeps running.

A change applies in place when only `owner.executable` or `owner.ahap_script`
differs from the running profile (the fingerprint of the rest of the profile
must match):

- The runner is replaced with `replace_runner` (see above). A call in flight
  finishes on the old runner; the swap waits up to 600 seconds.
- A seat that is down (its runner failed at start, or later) is rebuilt from
  its profile. The new owner is seated only when its adapter is available.
  An owner that herder serves itself (native Codex, OpenCode URL binding) is
  not rebuilt: its production claim is made only at start. The status says
  `failed` with the reason, and it needs a restart.
- A new instance is added when it needs no production claim.

These still need a restart. The owner keeps serving; the status says
`needs_restart` with a reason: a changed profile setting, a runner that holds
a writer lease, a runner that cannot be replaced, an instance removed from the
list, and an instance that needs a production claim (native Codex or OpenCode
URL binding).

The status file `<list>.status.json` is written atomically (mode 0600) after
each change and lists every seat:

```json
{"version":1,"instances":[{"instance":"a","executable":"/r/v2","runner":"swappable","state":"current","at_ms":1798176146447}]}
```

States: `current`, `updating`, `waiting` (the runner was busy; retried),
`failed` (with a `reason`; retried after 30 s, 60 s, 120 s, at most 300 s, and
a changed list resets the wait), `needs_restart` (with a `reason`). A new runner
that was rolled back is not tried again by time alone, because each try stops the
working runner: it stays `failed` until the list or a listed profile changes.
`runner` says what a list change can do: `swappable`, `leased` (writer lease, needs
a restart) or `none`. A listed profile that could not be read appears in `unread`
(`{"profile":path,"reason":...}`) and is read again by itself.
`deploy/fleet/adapter_refresh.py` updates, adds and rolls back adapters through this
file. The rows
of `discover_instances` for AHAP owners carry `"runner":{"executable":...}`.

## Version and capabilities

`initialize` is the first and only handshake per connection. Require
`ahapVersion:"0.1"` and the configured harness; reject mismatches with -32602,
and out-of-order or duplicate handshakes with -32600. Acceptance selects that
exact version independently of the MCP protocol date. Verify the returned
harness. Never silently downgrade. New methods and optional metadata are
additive; ignore unknown capabilities. Changing required fields, meanings,
effects or closed enum values requires a new negotiated version.

```json
{"harness":"example","name":"Example","capabilities":{"methods":["init","getSession"],"controlCapabilities":{"resume":false}}}
```

`capabilities.methods` is required: an array of unique nonempty case-sensitive
strings. It alone enables dispatch. `name` is optional for legacy peers.
Other capability fields are optional:

- `stopHook: {"ingressId":"example-v1"}` identifies the adapter's stop ingress for judge selectors. Omission disables stop-hook judging.
- `singleTurn: true` declares single-turn operation. Omission means false. This flag alone does not enable automatic continuation.
- `genUiHandoff: true` declares that a finished turn can end in a GenUI handoff button which the owner may click through `sessionHandoff` / `clickHandoff`. Omission means false.
- `registryArchive: true` declares that `session_archive` (with `archived: false` it brings a session back) is served by the owner as a reversible hide of the registry row with a stored reason. The adapter is not called and the remote chat stays as it is. Omission means false.

- `extensions: {"mcp":{"scopes":["global","project"],"transports":["stdio","http"],"actions":["list","add"]},"skill":{…}}` declares which MCP servers and skills the adapter can attach to its harness. `scopes` and `actions` list only what works: `list` means `listExtensions` is served; `add`, `remove`, `enable` and `disable` mean `applyExtension` accepts that change; `project` means a project directory is accepted. An omitted kind is unsupported, and `extension_list` answers `supported:false` for it. On `mcp`, `enableByDisplayName: true` means `enable` can look up an already saved server by its exact display name. It does not change validation for `add`, `remove`, `disable` or skills. An absent flag means the ordinary server ID is required. A row never carries headers, environment, command arguments or a full URL.
- `applyExtension` puts one change into effect and answers with what the harness itself shows afterwards: `working`, `needs_login`, `not_connected`, `disabled`, `removed` or `not_confirmed`. It is repeatable: the same change twice answers `changed:false`. With `needs_login` the adapter may name the tab that waits for the login: `login: {url, browserId, tabId}`, where `url` has no query. The adapter never asks for a password and never types one; the caller logs in there and repeats the same call to confirm. A refusal that proves nothing was changed carries `error.data` `{"outcome":"not_submitted","notSubmitted":true,"admitted":false,"reason":"<code>"}`; herder shows the code to the caller. Never put header or environment values into an answer or an error.

- `deliveryModes`: subset of `queue`, `sync`, `steer`, `start`.
- `controlCapabilities`: partial boolean map of `stableInputIdRequired`,
  `imageInput`, `fileInput`, `steer`, `cancelTurn`, `detach`, `resume`,
  `terminate`, `recover`, `fork`, `modelSwitch`, `subagents`, `events`, `projects`.
- `browserFeatures`: optional boolean `nativeConversationIds`, `queueAfterGeneration`,
  `chatCreation`, `accountArchiveViaCdp`, `projects`. `nativeProtocol`,
  `nativeStartAdmission`, `nativeAutomaticContinuation` are provider strings.

The **old aggregate bridge** lists the union after `ahap_list_adapters`, then checks the selected
`instance_id` for each call. That field is stripped before dispatch. Advertised
`init` runs lazily before first use. Reconnect requires a fresh handshake.

## Portable DTO schemas

`herder_ahap_mcp --contract` prints the machine contract without config or
driver startup. TS consumers can parse stdout as JSON; Rust consumers use
`herder::adapters::ahap_contract::{contract_document, by_name}` or the public
Serde DTOs in that module. `methods[name]` contains `tool`, `required`, `effect`,
`retryable`, `params` and `result`. Validate each schema independently (local
`$ref` resolves within that schema). `initialize` and `shutdown` have separate
params/result schemas; `event`, `error` and `errorCodes` describe notifications
and failures. These are wire values, not MCP text wrappers. The bridge publishes
input schemas; drivers enforce validation, authorization and native restrictions.

Omit absent optional inputs. Required nullable outputs must include their key.
IDs are opaque nonempty strings. Limits are positive integers; use absolute
workspace paths. `bytes_base64` is standard Base64 of raw bytes. Session
metadata, event data, native tool inputs, opaque settings and error details may
carry provider JSON. Internal signed delivery claims are not public send options.

### ChatGPT browser owner extension

The protected owner uses the optional `chatgptBinding` capability with the original
draft `id` and `input`. When the page shows a verified candidate (this attempt's own
ticket and click, the exact rendered input and its attachments, a fresh `/c/` route),
the adapter binds it at once and returns `{bound:true,route,message}`: a chat herder
just created never needs a question. When the page cannot be observed it returns
`{digest:"unseen",text}` without fencing the attempt: receipt recovery binds it later,
and no question is asked. An already pending question's `confirm` re-observes and
binds the verified candidate. This operation never sends a chat message and is
not a generic HarnessAdapter tool.

## Methods (HarnessAdapter)

An adapter advertising `capabilities.accountSync: true` also answers the supervisor's
`accountSync({limits?: {minute, hour}}) → {hostId, wait}` after `initialize`, before
`init`, and during other calls. This idempotent exchange applies the current limits
in memory and reports the account pause without opening a tab. The core repeats it
every second so saved settings and challenges reach an unattended runner.
An owner wait on this response or a session's `meta.wait` has `reason` (`captcha`
or `sign_in`), `since` (epoch milliseconds), `until: null` and optionally `chat`.
Browser adapters include the page `url` and `hostId` for the owner. The core uses
the display `name` from `initialize` in the letter and the human request.
`noticeReady: false` suppresses a transient redraw. The core owns both notifications,
keyed by instance, reason and since. Each destination keeps its own receipt and
retries while the wait persists after 30 seconds, 1 minute, 5 minutes and then
every 15 minutes. An account pause alone does not change activity.

`initialize({ahapVersion:"0.1",harness}) → {harness,name?,capabilities:{methods:string[],…}}`
and `shutdown({}) → null` are mandatory connection messages, once per process,
owned by the supervisor, not callable adapter tools. `init` runs once before use.
Only advertise usable operations in `methods`. Required (R) means required by
the TS interface; optional (O) includes extensions. A partial driver must omit
unsupported methods, even required TS stubs, and reject them with -32601.
Metadata properties are not RPCs. Parameter lists denote **objects**; omitted
types are strings, `?` means optional on input, nullable on output. `id` is the
exact native session ID (also for TS `sessionId`). Named DTOs refer to
`src/types/common.ts` with the wire adaptations below. MCP callers must send
`id` for `respondPermission`: only the Rust DTO accepts legacy `sessionId`;
the bridge forwards keys unchanged. Never supply both. Proxies must never
substitute session keys from other instances. Promises unwrap, void becomes null.
AbortSignal and callbacks are local resources, never JSON. `read` is observational; `once`
is a non-idempotent mutation: submit once, never replay on timeout, disconnect
or unknown outcome. Preserve inputId for reconciliation, not automatic retry.
`local` is idempotent registration or initialization per connection.
`retryable` denotes read eligibility, not automatic retry. Never replay unknown
methods, connection calls or drains. Use a stable caller-generated `options.inputId`
for delivery (mandatory when advertised) and explicit `queue` where required.
After uncertainty query admission by instance, session and input ID or inspect
native history. `pending`, `unknown`, missing receipts and `not_found` do not
authorize replay. For create, reconcile by name and workspace; for control,
reread target state. A JSON-RPC ID is not a deduplication key.

| Method | Params | Result | TS | Semantics | MCP tool |
|---|---|---|---|---|---|
| `init` | — | null | R | local | `ahap_init` |
| `isReady` | — | boolean | O | read | `ahap_is_ready` |
| `getExecutionProfile` | — | string dictionary | O | read | `ahap_get_execution_profile` |
| `readCompletionState` | id | CodexTurnState? | O | read | `ahap_read_completion_state` |
| `observeTurn` | id, turnId?, lastMessageId? | ObserveTurnResult | O | read | `ahap_observe_turn` |
| `validateTurnModel` | model | null | O | read | `ahap_validate_turn_model` |
| `listSessions` | options?:ListSessionsOptions | AgentSession[] | R | read | `ahap_list_sessions` |
| `listActiveSessions` | — | AgentSession[] | O | read | `ahap_list_active_sessions` |
| `getSessionSnapshotReceipt` | — | SessionSnapshotReceipt | O | read | `ahap_get_session_snapshot_receipt` |
| `findNamedSessions` | name, cwd | AgentSession[] | O | read | `ahap_find_named_sessions` |
| `getSession` | id, options?:{includeMetrics?:boolean, includeLimit?:boolean, attachmentDeliveryOnly?:boolean} | AgentSession? (Claude Web: meta.limit on request); SessionAttachmentMetadata only with the opt-in attachment option | R | read | `ahap_get_session` |
| `getNativeWorkspaceDirectory` | id | {hostId,harness,sessionId,cwd}? | O | read | `ahap_get_native_workspace_directory` |
| `getParent` | id | AgentSession? | O | read | `ahap_get_parent` |
| `listChildren` | id | AgentSession[] | O | read | `ahap_list_children` |
| `getCoordinationActiveTurnId` | id | string? | O | read | `ahap_get_coordination_active_turn_id` |
| `getCoordinationMessageAdmission` | id, inputId | MessageAdmissionResult | O | read | `ahap_get_coordination_message_admission` |
| `getMessageAdmission` | id, inputId, cwd? | MessageAdmissionResult | O | read | `ahap_get_message_admission` |
| `getPermissionState` | id | HarnessPermissionState? | O | read | `ahap_get_permission_state` |
| `getSessionSettings` | id | NativeSessionSettings | O | read | `ahap_get_session_settings` |
| `getServiceTier` | id | SessionServiceTierState | O | read | `ahap_get_service_tier` |
| `getTranscript` | id | string? | O | read | `ahap_get_transcript` |
| `getRawTranscript` | id | {bytes_base64,complete:boolean,source,timestampCoverage,limitations?}? | O | read | `ahap_get_raw_transcript` |
| `getCodexHistoryPage` | id, limit:number, cursor? | CodexHistoryPage? | O | read | `ahap_get_codex_history_page` |
| `getSessionMessages` | id, limit?:number, recoverInputId? (Claude) | SessionMessageView[]? | O | read | `ahap_get_messages` |
| `getArchiveObservation` | id | {messages: SessionMessageView[], index_observations: {id,metadata}[]} | O | read | `ahap_get_archive_observation` |
| `listHistory` | options:{ids,fromMs,toMs,after?:{id:number}} | {entries:{id,atMs,role,text}[],read:id[],pending:id[],next?:{id:number}}: what the sessions said and which tools they called in the span; `pending` ones are ready on a later call, and `next` counts the entries already given of a session that goes on, to be passed back in `after` | O | read | `ahap_list_history` |
| `getSessionMessagesPage` | id, limit?:number | SessionMessageHistoryPage? | O | read | `ahap_get_session_messages_page` |
| `getFirstUserMessage` | id | SessionMessageView? | O | read | `ahap_get_first_user_message` |
| `getNativeMessageLinkage` | id | {latestUserId?,finalAssistantId?,finalAssistantNativeParentMessageId?}? | O | read | `ahap_get_native_message_linkage` |
| `readModelCatalog` | forceRefresh?:boolean | ModelObservation | O | read | `ahap_read_model_catalog` |
| `listModels` | — | string[] | O | read | `ahap_list_models` |
| `listExtensions` | options?:{kind?, cwd?} (kind is mcp or skill, cwd an absolute directory) | Extension[] | O | read | `ahap_list_extensions` |
| `applyExtension` | options:{change, kind, name, project?, server?, content?, force?} (change is add, remove, enable or disable; server is a remote `{url, headers?}` or a local `{command, environment?, cwd?}`; content is SKILL.md) | ExtensionReceipt {outcome, changed, scope, status?, error?, source?, login?} | O | once | `ahap_apply_extension` |
| `applySkillSwitch` | options:{changes:[{change,kind,name,project?}]} (1–256 skill enable or disable changes; one action and scope) | [{name,receipt?:ExtensionReceipt,code?:string}] | O | once | `ahap_apply_skill_switch` |
| `invalidateHistory` | id | null | O | once | `ahap_invalidate_history` |
| `createSession` | options:CreateSessionOptions (including optional child creation below) | AgentSession | O | once | `ahap_create_session` |
| `renameSession` | id, options:{title} | SessionRenameOutcome | O | once | `ahap_rename_session` |
| `sendMessage` | id, options:SendMessageOptions | SendMessageResult | R | once | `ahap_send_message` |
| `sendActiveMessage` | id, options:ActiveOptions | ControlResult | O | once | `ahap_send_active_message` |
| `stopSession` | id, inputId? | ControlResult | R | once | `ahap_stop_session` |
| `cancelTurn` | id, inputId?, inputMessageId? (required with `cancelByInput`) | ControlResult or `{sessionId, inputMessageId, cancelled}` | O | once | `ahap_cancel_turn` |
| `stopTurn` | id | ControlResult (turn cancellation alias) | O | once | `ahap_stop_turn` |
| `detach` | id | ControlResult | O | once | `ahap_detach` |
| `terminate` | id | ControlResult | O | once | `ahap_terminate` |
| `archiveSession` | id | ControlResult | O | once | `ahap_archive_session` |
| `unarchiveSession` | id | ControlResult | O | once | `ahap_unarchive_session` |
| `compactSession` | id, options:CompactSessionOptions | ControlResult | O | once | `ahap_compact_session` |
| `recover` | id, message? | ControlResult | O | once | `ahap_recover` |
| `forkSession` | id, message? | ControlResult | O | once | `ahap_fork_session` |
| `resumeSession` | id | {ok:boolean,error?,notSubmitted?:boolean,nonRetryable?:boolean,admitted?:boolean,quotaBlock?} | O | once | `ahap_resume_session` |
| `respondPermission` | id, permissionId, response:allow/deny, remember?:boolean | {ok:boolean,error?} | R | once | `ahap_respond_permission` |
| `setPermissions` | id, options:SetPermissionsOptions | {ok:boolean,error?} | R | once | `ahap_set_permissions` |
| `setServiceTier` | id, tier:normal/fast | SessionServiceTierResult | O | once | `ahap_set_service_tier` |
| `changeModel` | id, model | ControlResult | O | once | `ahap_change_model` |
| `setSessionPinned` | id, pinned:boolean | ControlResult | O | once | `ahap_set_session_pinned` |
| `subscribeEvents` | — | null | O | local | `ahap_subscribe_events` |
| `pollEvents` | — | {events:HarnessEvent[],dropped:number} | O | once | `ahap_poll_events` |
| `listProjects` | — | project array | O | read | `ahap_list_projects` |
| `createSessionWithOptions` | options:CreateSessionOptions | AgentSession | O | once | `ahap_create_session_with_options` |
| `getQueuedContinuationState` | id | AgentSession? | O | read | `ahap_get_queued_continuation_state` |

`getArchiveObservation` is optional and returns an empty message envelope when
there is no retained observation. It is not a request to fetch a chat:
a runner must not open, navigate, or claim a tab or send to a provider in
response. ChatGPT serves it from confirmed browser stream events. The owner
applies its normal exact-session read grant before making the request and
treats the result as partial history. Older runners may omit the method.

For a declared `permissionReplyReadbackV1:true` capability, a non-remembered response additionally returns `permissionReplyReceipt` with `receiptType:permission-reply-readback-v1`, exact `sessionId`, `permissionId`, attempted `response`, literal `acknowledged` and `state:request_gone|unknown`. `request_gone` requires a successful addressed reply and a complete exact session post-read that no longer includes the ID; it does **not** prove which decision was applied. Unverifiable results stay unknown and non-retryable. The legacy `ok` remains the transport acknowledgement, not this evidence; no automatic or opposite retry is authorized by either.

The owner web panel uses this capability only for an exact current owner/session binding with both read and write grants. The existing permission-mode summary remains count-only. A separate owner-only selected-session actionability read returns only the first answerable pending ID in native order, its one-based native ordinal and total pending count (including requests answerable only in the native UI), and its bounded literal tool/reason/command facts and exact resource arrays when available, with an opaque detail hash (or unavailable/unsupported); it never enumerates candidate requests. An unanswerable request may be skipped, but a current first answerable request with a retained uncertain reply is not automatically advanced past. The user must explicitly answer each exact request; no allow-all or auto-answer. No meaningful bounded description means no panel approval. The read verifies the current scope and both grants before and after native I/O, outside the exclusive write gate during the slow native read. Explicit allow/deny is always non-remembered. A new separate `permissionReplyDetailV1:true` capability declares support for optional AHAP `expectedDetail`, matched to the latest exact pending native row (including the unjoined resource array) before the native reply; callers that omit it retain legacy behavior. The panel requires both capabilities. Before dispatch the owner re-reads the exact pending request under the existing authority gate, compares the displayed detail hash, and durably claims the request ID independently of the decision; only a proven pre-claim detail change permits explicit fresh approval after reread. The adapter checks the full expected detail again before the native reply. A stale, changed, missing or non-first selected ID never shifts the mutation to a different pending ID; even an exact targeted read or a previously valid detail hash cannot skip earlier answerable work. Retained already-admitted receipts are read back without a new native call. The same or opposite answer cannot create a second native write, including after an unknown response or restart. The panel reports only acknowledged request disappearance, not proof of the applied decision; unsupported owners and ambiguous/multiple pending requests must be handled in the native UI.


A declared `renameSessionExpectedTitleV1:true` capability supports optional literal `expectedPriorTitle` on existing `renameSession.options`, checked against the exact current native row before any write. Only a declared capable adapter is used by the separate owner-panel rename path; a label save never calls it. The panel previews exact current title and an editable title proposed from the saved label, verifies both read/write grants and exact current owner binding, checks prior title, durably claims the explicit operation, and dispatches once. The guarded AHAP OpenCode adapter returns `renameReceiptType:rename-expected-title-v1`, exact `sessionId` and title, plus `state:confirmed|not_attempted|unknown`. A confirmed result includes exact `previousTitle` and matching post-read title; a pre-write mismatch reports `expectedPriorTitle` with `not_attempted`. The same operation ID always returns its retained receipt and never dispatches twice. A retained unknown is shown as `priorUnknown:true` on fresh exact preview; it does not permanently disable a later explicit operation with a different ID and current expected prior title. The explicit POST binds the literal `priorUnknownAcknowledged` warning and rechecks retained uncertainty under the claim gate; a stale pre-warning preview cannot submit a new operation if an unknown appeared meanwhile. The preview is not proof that the old operation had no effect: a delayed old write may race a new one. No automatic retry; the native window remains an alternative. Native OpenCode currently uses GET then PATCH then GET: this is not an atomic provider compare-and-set, so independent concurrent native renames can race; confirmation proves the observed post-read title, not exclusive attribution. No additional public MCP action is introduced.

`pollEvents` is a pull extension for supervisors without a notification sink.
Subscribe first, then drain the bounded connection queue; `dropped` counts
lost events since the last drain. Re-subscribing does not add another listener.
Direct clients use notifications instead. A poll-only supervisor sets
`AHAP_EVENT_DELIVERY=poll`: queue events instead of writing unsolicited
notifications. A polling adapter should advertise both methods. Queue bounds
are provider-specific. The Rust client skips unsolicited events while awaiting
replies; poll only if advertised. After drops or reconnect, refresh snapshots.
Shutdown/EOF releases the listener. `sendActiveMessage` requires a stable
`options.inputId` and a message; queue/start are not active-turn modes.
The TS active-turn route accepts optional `queue:false`, `steer:true`,
`activeTurnOnly:true`, model, task settings and `origin:"automation"` where
supported. It rejects internal delivery claims, attachments and human bypass
fields. OpenCode automation must use the existing synthetic queue instead.
A runner that declares `cancelByInput: true` stops a turn only when `inputMessageId` names
the input running now; herder's `session_stop` uses it. Without it (and without a native
browser's `cancelTurn` control) `session_stop` only holds further messages.

Claude SDK's legacy `cancelTurn` additionally requires `inputMessageId` (UUID)
and returns `{sessionId,inputMessageId,cancelled}`; it is not `stopTurn`.

### Creating a chat inside a session

`session_create.parent` is an optional writable `session_ref` on the selected
instance. It is independent of `sender` and notification routing. Without
`capabilities.createInsideSession: true` the host refuses with `effect: none`.
For a text prompt the host resolves the parent and calls `createSession` once:

```json
{"options":{"name":"Replies","cwd":"/work","parent":"native-parent-id","prompt":"First message","requestKey":"stable-intent-key"}}
```

The adapter posts the prompt in the parent and opens its reply chain. Return
the child `AgentSession` with `parentThreadId` equal to the native parent and
`nativeInputMessageId` equal to the stored root message ID. The host skips the
usual first `sendMessage`. Replaying the key must return the same child. A lost
receipt after a possible post is unknown; never repost or fall back to the room.

### Observing a turn for a workflow

Use `observeTurn` only when it was advertised in `capabilities.methods`.
It reads the exact session, and when `turnId` is supplied it must not use a
different turn. An omitted `turnId` asks for the latest turn the adapter can
observe. The caller treats `activity` only as an opaque change marker.
No observation admits an input, settles a question, or authorizes a resend.

`sessionId` echoes `id`; `turnId` echoes the supplied selector and is omitted
when no selector was supplied. The `observation` carries `terminal_turn`,
`activity`, `last_assistant`, and `outcome`. The latter is `{"Ok":null}` when
there is no new final answer, `{"Ok":{"message_id":"…","text":"…"}}` for a new
final answer, or `{"Err":"…"}` for a turn failure. The exact `lastMessageId`
suppresses returning the same answer again; it does not change `terminal_turn`.
When a targeted turn cannot be found, return no answer and no terminal proof.
When a read fails, include `read_error` and no terminal proof or answer. An
observed native form can appear as `native_question` while the turn is still
active. It does not declare support for answering forms.

## Events (notifications)

The legacy push form emits these as JSON-RPC notifications with `method:"event"`.
The supervisor wraps each into a `HarnessEvent` and fans out to every
listener (supervisor, permission-control notice-bridge, UI event bus).

| `params.kind` | Meaning | MCP tool (entry in `structuredContent.events`) |
|---|---|---|
| `session.created` | A new native session appeared. | `ahap_poll_events` |
| `session.updated` | A session's metadata changed. | `ahap_poll_events` |
| `session.deleted` | A session is gone. | `ahap_poll_events` |
| `turn.started` | A model turn started. | `ahap_poll_events` |
| `turn.completed` | A model turn finished. | `ahap_poll_events` |
| `turn.failed` | A model turn failed. | `ahap_poll_events` |
| `message.updated` | A message was appended or edited. | `ahap_poll_events` |
| `permission.requested` | The harness is asking the user to allow an action. | `ahap_poll_events` |
| `permission.resolved` | A permission request was answered. | `ahap_poll_events` |
| `model.changed` | The chat's model was changed. | `ahap_poll_events` |
| `process.connected` | Adapter successfully connected to its backend. | `ahap_poll_events` |
| `process.disconnected` | Adapter lost its backend. | `ahap_poll_events` |

Notifications carry `params: HarnessEvent` with required `kind` and `harness`,
optional strings `sessionId`, `at`, `nativeType`, `messageId`, `permissionId`,
optional `status: AgentStatus`, `completionState: CodexTurnState` and optional
`data` object. There is no request id or acknowledgement.

## Error codes

| Legacy code | Meaning | MCP representation |
|---|---|---|
| `-32700` | Parse error. | Same JSON-RPC code. |
| `-32600` | Invalid request. | Same code for malformed envelopes; after routing, AHAP phase errors are tool errors. |
| `-32601` | Method not implemented. | Same code for unknown MCP RPC; unknown/unsupported tool is `-32602`. |
| `-32602` | Invalid params. | MCP envelope error for malformed `tools/call` or mismatched AHAP describe; tool argument validation after routing is a tool error. |
| `-32603` | Internal adapter error. | MCP protocol failure or tool error when the adapter was invoked. |
| `-32000` | Adapter-specific business error. | MCP complete result with `isError: true`, human-readable text and original code/message/data in `_meta["com.github.megamen32.agent-herder/ahapError"]`; no legacy MCP JSON-RPC code. |
| `-32001` | Result exceeds frame budget; the effect may have happened. | Same tool-error metadata convention. Reduce read pages; reconcile mutations. |
| — | Unsupported MCP protocol version. | MCP `-32022`, with the supported protocol versions, independent of AHAP version. |

For a routed tool error, the metadata preserves the original AHAP code,
message and data; unstructured errors and missing receipts never authorize
a retry. In particular retain `outcome`, `retryable`, `notSubmitted`,
`admitted`, `nonRetryable`, quota diagnostics, native IDs and the exact
scope of the call.

`error` has integer `code`, string `message` and optional JSON `data`.
`data:{method:"sendMessage",outcome:"unknown",retryable:false}` requires
reconciliation. A result with `ok:false` is an application receipt. Preserve
`notSubmitted`, `nonRetryable`, `admission`, quota details and native IDs.
Reject unsupported methods before effects; never switch providers after an
ambiguous write.

For `sendMessage` only, an adapter may return `-32000` with
`error.data:{admitted:true,nonRetryable:true,reason:"..."}` when the input was
admitted and its turn failed. Optional `nativeInputMessageId`, `inputId`,
`sessionId` and `harness` belong to this invocation; contradictory or unrelated
fields are not admission evidence. The owner preserves a bounded reason and
only a genuine native receipt. It records the delivery effect as confirmed,
but the task result is a terminal error `native_turn_failed` with
`admitted:true,nonRetryable:true,retry:"forbidden"`, never a successful turn or
permission to send again. Missing receipt is not a before-send refusal;
a supplied malformed, stale or mismatched receipt is UNKNOWN instead.
The workflow host retains terminal admission evidence through finalization
and refuses same-run resume that could send the already admitted input again.

## What moves out of the TS heap

A 200 KB TS adapter source compiles to a few hundred MB of V8 JIT code,
plus its parsed AST and module graph, all in the supervisor heap. Moving
the bridge to a Go subprocess means:

- the supervisor imports only the **~300-line** `ExternalProcessAdapter`
  shim, not the 200 KB of harness-specific code;
- the Go subprocess has its own (much smaller, natively compiled) heap;
- the supervisor's V8 heap stays bounded by the control plane.

This is what makes `--max-old-space-size=512` realistic without giving
up the heavy harness bridges.


## Wiring an external adapter to a harness (Go adapter for every driver)

The supervisor accepts external adapter processes for ANY harness through one
environment variable (JSON array):

    AGENT_HERDER_EXTERNAL_ADAPTERS='[
      {"harness":"codex","command":"/home/roomhacker/agents-projects/agent-herder/external-adapters/go/session-reader/session-reader-adapter"},
      {"harness":"claude","command":"/abs/path/adapter","args":["--flag"],"env":{"CLAUDE_PROJECTS_DIR":"/srv/claude"}}
    ]'

Rules:
- `command` must be absolute; `args`, `cwd`, `env`, `requestTimeoutMs` and
  `shutdownGraceMs` are optional; up to 12 entries; one entry per harness.
- The external process must speak AHAP and answer `initialize`. When it
  does, it takes over the harness's read surface — exactly the methods it
  declared in `initialize` — while the builtin TypeScript adapter keeps
  control, delivery and every optional surface the subprocess does not
  implement.
- When the process cannot start or does not answer, the supervisor logs one
  line and falls back to the builtin TypeScript adapter, so a broken binary
  never takes a driver down.

`external-adapters/go/session-reader` is the generic read-only Go adapter for
every driver with an on-disk session store (codex, opencode, zcode, hermes,
claude; minimax-code keeps its dedicated Phase A port). It advertises only
`init`, `listSessions`, `getSession` and `getSessionMessages`, so a harness
routed to it keeps control and delivery on its builtin adapter surface until
the Go port implements them.

## Legacy TypeScript split semantics (not the AHAP MCP bridge)

Two wiring points apply the same split:

- `applyExternalAdapterOverrides` wraps the harness factories, so the adapter
  registry serves the split adapter when it lazily creates one.
- `applyExternalAdapterOverridesToLiveAdapters` runs once after the startup
  init barrier (`await Promise.allSettled(inits)` in `src/index.ts`) and wraps
  every live adapter whose harness has an entry; the mesh, the fleet API and
  the autopilot all read the same adapter map, so every later call is served
  by the split.

Routing rules inside the split adapter:

- Methods the subprocess declared (typically `init`, `listSessions`,
  `getSession`, `getSessionMessages`, `subscribeEvents`) go to the subprocess.
- Everything else — `sendMessage`, `stopTurn`, `createSession`, resume,
  permission and coordination surfaces — goes to the builtin adapter.
- `type` and `name` come from the subprocess, so logs and the registry show
  which binary serves the reads; `controlCapabilities` stays the builtin's,
  because the builtin still drives the harness.
- Events from both sides fan out to one listener.
- When the subprocess dies, its next call is served by the builtin adapter
  and the failure is logged: a crashed binary degrades read latency instead
  of taking the harness down.

The live runtime configuration (drop-in
`~/.config/systemd/user/agent-herder.service.d/60-external-adapters.conf`)
routes every driver with an on-disk session store to its Go adapter: codex,
opencode, zcode, hermes and claude share
`external-adapters/go/session-reader/session-reader-adapter`, and minimax-code
keeps its dedicated `external-adapters/go/minimax-code/minimax-code-adapter`.

### Exact session attachment delivery (optional v1)

An adapter may declare `controlCapabilities.sessionAttachmentDeliveryV1: true`.
This does not declare instance-wide image or file support. An existing session
row may then publish `meta.attachmentDelivery` with literal booleans
`imageInput`, `fileInput` and positive integer `maxFiles`, `maxTotalBytes`.
The owner verifies the exact session and instance before exposing it. For an
explicit attachment upload or an attached message, the existing authorized
`session_context` read rechecks this declaration: the adapter answers
`getSession` with `options.attachmentDeliveryOnly: true` using the exact id
and the same metadata, without opening a page. The owner rejects a mismatched,
missing or malformed v1 response before dispatch. The panel keeps its existing
per-owner blob binding and caps the budget at 16 files / 2 MiB total (or less
if declared). Legacy adapters without this opt-in retain their existing
instance declaration; text-only sends do not request attachment metadata.
The ChatGPT native adapter declares ordinary conversation routes and existing
admitted drafts bound to an ordinary route; Dot rooms and task topics, and
pending/uncertain/unverified drafts are not attachment-capable.
