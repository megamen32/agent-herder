# External Adapter Protocol (AHAP) — v0.1

**Status:** draft
**Goal:** let any harness adapter of agent-herder be implemented in any
language that can speak JSON-RPC 2.0 over stdio (Go, Rust, Python, C, …).

The TS process (the agent-herder supervisor) stays lightweight: it owns
the registry, the event bus, the MCP/HTTP control plane, the autopilot
loop and the human-request notice bridge. Heavy per-harness bridge code
(talks to a native binary, parses 200 KB of native protocol state, etc.)
moves into a separate subprocess.

This is the same shape as the existing `AcpAdapter` and `CodexAppServerAdapter`,
but the protocol is general: any language can implement it.

## Transport

- One subprocess per adapter instance, spawned by the supervisor via
  `spawnIsolatedWorkload` (existing helper) with `stdio: ["pipe", "pipe", "pipe"]`.
- Newline-delimited JSON (ndjson), one JSON-RPC 2.0 message per line.
- Bidirectional: requests flow in both directions. The supervisor calls
  the adapter; the adapter emits notifications.

## Message envelope

```jsonc
// Request (supervisor -> adapter)
{"jsonrpc":"2.0","id":"req_1","method":"listSessions","params":{"options":{}}}

// Response (adapter -> supervisor)
{"jsonrpc":"2.0","id":"req_1","result":[...]}

// Error response
{"jsonrpc":"2.0","id":"req_1","error":{"code":-32603,"message":"not implemented"}}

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
5. On supervisor shutdown, it sends `shutdown` and waits up to 5 s before
   SIGTERM.

## Methods (HarnessAdapter)

`initialize({ahapVersion:"0.1",harness}) → {harness,name,capabilities:{methods:string[],…}}`
and `shutdown({}) → null` are mandatory connection messages, once per process,
owned by the supervisor, not callable adapter tools. `init` runs once before use.
Only advertise usable operations in `methods`. Required (R) means required by
the TS interface; optional (O) includes extensions. A partial driver must omit
unsupported methods, even required TS stubs, and reject them with -32601.
Metadata properties are not RPCs. Parameter lists denote **objects**; omitted
types are strings, `?` means optional on input, nullable on output. `id` is the
exact native session ID (also for TS `sessionId`). Named DTOs refer to
`src/types/common.ts`. For legacy `respondPermission` callers `sessionId` is
accepted as an alias of `id`; conflicting IDs are invalid. Proxies must never
substitute session keys from other instances. Promises unwrap, void becomes null.
AbortSignal and callbacks are local resources, never JSON. `read` is observational; `once`
is a non-idempotent mutation: submit once, never replay on timeout, disconnect
or unknown outcome. Preserve inputId for reconciliation, not automatic retry.
`local` is idempotent registration or initialization per connection.

| Method | Params | Result | TS | Semantics |
|---|---|---|---|---|
| `init` | — | null | R | local |
| `isReady` | — | boolean | O | read |
| `getExecutionProfile` | — | string dictionary | O | read |
| `readCompletionState` | id | CodexTurnState? | O | read |
| `validateTurnModel` | model | null | O | read |
| `listSessions` | options?:ListSessionsOptions | AgentSession[] | R | read |
| `listActiveSessions` | — | AgentSession[] | O | read |
| `getSessionSnapshotReceipt` | — | SessionSnapshotReceipt | O | read |
| `findNamedSessions` | name, cwd | AgentSession[] | O | read |
| `getSession` | id, options?:{includeMetrics?:boolean} | AgentSession? | R | read |
| `getNativeWorkspaceDirectory` | id | {hostId,harness,sessionId,cwd}? | O | read |
| `getParent` | id | AgentSession? | O | read |
| `listChildren` | id | AgentSession[] | O | read |
| `getCoordinationActiveTurnId` | id | string? | O | read |
| `getCoordinationMessageAdmission` | id, inputId | MessageAdmissionResult | O | read |
| `getMessageAdmission` | id, inputId, cwd? | MessageAdmissionResult | O | read |
| `getPermissionState` | id | HarnessPermissionState? | O | read |
| `getSessionSettings` | id | NativeSessionSettings | O | read |
| `getServiceTier` | id | SessionServiceTierState | O | read |
| `getTranscript` | id | string? | O | read |
| `getRawTranscript` | id | {bytes_base64,complete:boolean,source,timestampCoverage,limitations?}? | O | read |
| `getCodexHistoryPage` | id, limit:number, cursor? | CodexHistoryPage? | O | read |
| `getSessionMessages` | id, limit?:number | SessionMessageView[]? | O | read |
| `getSessionMessagesPage` | id, limit?:number | SessionMessageHistoryPage? | O | read |
| `getFirstUserMessage` | id | SessionMessageView? | O | read |
| `getNativeMessageLinkage` | id | {latestUserId?,finalAssistantId?,finalAssistantNativeParentMessageId?}? | O | read |
| `readModelCatalog` | forceRefresh?:boolean | ModelObservation | O | read |
| `listModels` | — | string[] | O | read |
| `invalidateHistory` | id | null | O | once |
| `createSession` | options:CreateSessionOptions | AgentSession | O | once |
| `renameSession` | id, options:{title} | SessionRenameOutcome | O | once |
| `sendMessage` | id, options:SendMessageOptions | SendMessageResult | R | once |
| `sendActiveMessage` | id, options:SendMessageOptions | ControlResult | O | once |
| `stopSession` | id, inputId? | ControlResult | R | once |
| `cancelTurn` | id, inputId? | ControlResult | O | once |
| `stopTurn` | id | ControlResult (turn cancellation alias) | O | once |
| `detach` | id | ControlResult | O | once |
| `terminate` | id | ControlResult | O | once |
| `archiveSession` | id | ControlResult | O | once |
| `unarchiveSession` | id | ControlResult | O | once |
| `compactSession` | id, options:CompactSessionOptions | ControlResult | O | once |
| `recover` | id, message? | ControlResult | O | once |
| `forkSession` | id, message? | ControlResult | O | once |
| `resumeSession` | id | {ok:boolean,error?,notSubmitted?:boolean,nonRetryable?:boolean,admitted?:boolean,quotaBlock?} | O | once |
| `respondPermission` | id, permissionId, response:allow/deny, remember?:boolean | {ok:boolean,error?} | R | once |
| `setPermissions` | id, options:SetPermissionsOptions | {ok:boolean,error?} | R | once |
| `setServiceTier` | id, tier:normal/fast | SessionServiceTierResult | O | once |
| `changeModel` | id, model | ControlResult | O | once |
| `setSessionPinned` | id, pinned:boolean | ControlResult | O | once |
| `subscribeEvents` | — | null | O | local |
| `pollEvents` | — | {events:HarnessEvent[],dropped:number} | O | once |
| `listProjects` | — | project array | O | read |
| `createSessionWithOptions` | options:CreateSessionOptions | AgentSession | O | once |
| `getQueuedContinuationState` | id | AgentSession? | O | read |

`pollEvents` is a pull extension for supervisors without a notification sink.
Subscribe first, then drain the bounded connection queue; `dropped` counts
lost events since the last drain. Re-subscribing does not add another listener.
Direct clients use notifications instead. A poll-only supervisor sets
`AHAP_EVENT_DELIVERY=poll`: queue events instead of writing unsolicited
notifications. A polling adapter should advertise both methods. The TS
runner implementation in the follow-up PR retains the newest 64 events up to
48 KiB each in this mode.
Shutdown/EOF releases the listener. `sendActiveMessage` requires a stable
`options.inputId` and a message; queue/start are not active-turn modes.
The TS active-turn route accepts optional `queue:false`, `steer:true`,
`activeTurnOnly:true`, model, task settings and `origin:"automation"` where
supported. It rejects internal delivery claims, attachments and human bypass
fields. OpenCode automation must use the existing synthetic queue instead.
Claude SDK's legacy `cancelTurn` additionally requires `inputMessageId` (UUID)
and returns `{sessionId,inputMessageId,cancelled}`; it is not `stopTurn`.

## Events (notifications)

The adapter emits these as JSON-RPC notifications with `method:"event"`.
The supervisor wraps each into a `HarnessEvent` and fans out to every
listener (supervisor, permission-control notice-bridge, UI event bus).

| `params.kind` | Meaning |
|---|---|
| `session.created` | A new native session appeared. |
| `session.updated` | A session's metadata changed. |
| `session.deleted` | A session is gone. |
| `turn.started` | A model turn started. |
| `turn.completed` | A model turn finished. |
| `turn.failed` | A model turn failed. |
| `message.updated` | A message was appended or edited. |
| `permission.requested` | The harness is asking the user to allow an action. |
| `permission.resolved` | A permission request was answered. |
| `model.changed` | The chat's model was changed. |
| `process.connected` | Adapter successfully connected to its backend. |
| `process.disconnected` | Adapter lost its backend. |

Notifications carry `params: HarnessEvent` with required `kind` and `harness`,
optional strings `sessionId`, `at`, `nativeType`, `messageId`, `permissionId`,
optional `status: AgentStatus`, `completionState: CodexTurnState` and optional
`data` object. There is no request id or acknowledgement.

## Error codes

| Code | Meaning |
|---|---|
| `-32700` | Parse error (bad JSON). |
| `-32600` | Invalid request. |
| `-32601` | Method not implemented (the adapter declared it unsupported). |
| `-32602` | Invalid params. |
| `-32603` | Internal adapter error. |
| `-32000` | Adapter-specific business error (see `error.data`). |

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
