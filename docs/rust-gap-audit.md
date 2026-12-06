# Rust switch-over audit
29 November 2026 · server-100 · source `d056a43a`

**Keep the TS fleet serving its existing consumers.** The installed Rust owner answers node discovery. Its Codex model catalog returns an explicit unsupported result. The Rust HTTP executable wires an unavailable OAuth authority and an empty application port. Both the connector and dashboard depend on work outside the native stdio catalog.

## Scope and counting

The TS SDK fixture registered **109** tools and advertised **50** under the default projection. Hidden originals remain callable. Optional integrations add registrations. The native catalog declares **14** names with action-specific schemas. Dividing 14 by 50 would measure naming conventions, not feature coverage. One filtered TS test captured both SDK catalogs using the existing in-memory transport in `tests/mcp-catalog-contract.test.ts:17`. No legacy suite was run.

Tracked physical lines (includes blanks, comments and colocated tests):

- src: 131,630 lines across 496 files.

- crates/herder: 91,338 lines across 188 files.

- crates/herder-http: 1,132 lines across 7 files.

- crates/herder-compat: 985 lines across 10 files.

- crates/codex-rollout-page: 220 lines across 1 files.

## MCP tool matrix

Each row gives the TS purpose, top-level argument names across overloads, and the closest Rust operation. Source references identify the registry or facade. The Rust action definitions are in `crates/herder/src/mcp/catalog.rs:110–124`; compatibility helpers in `crates/herder-compat/src/edge.rs:33` depend on upstream capabilities. The translator forwards native names. It does not restore the TS name or argument contract. PARTIAL means a narrower action, schema or helper exists; MISSING means no corresponding public operation was identified. S is a local mapping, M is one subsystem, L spans runtime or multiple owners. Sizes estimate remaining engineering scope, not elapsed time.

|TS name|Advertised|Purpose|Arguments|Rust counterpart|Parity / size|TS evidence|
|---|---|---|---|---|---|---|
| qa_control | yes | Control only synthetic QA fixtures bound to the existing OpenCode/ZCode QA session references | action, scenarioId, operationId, expectedRevision, fixture, choice, text | — | MISSING / M | src/index.ts:970 |
| read_message | yes | Use saveToFile to select the operation; native ownership, permission and confirmation checks remain enforced | messageId, offset, limit, saveToFile / messageId, cwd, saveToFile | session.messages / attachment | PARTIAL / M | src/mcp/control-plane-tools.ts:54 |
| save_message_to_file | hidden | Save an exact stored long message to a fixed private file inside an existing workspace on this MCP host | messageId, cwd | session.messages / attachment | PARTIAL / M | src/mcp/control-plane-tools.ts:64 |
| job_list | hidden | List Agent Herder long-running jobs | limit | — | MISSING / M | src/mcp/control-plane-tools.ts:70 |
| job_get | hidden | Read one Agent Herder job, including progress and result/error when terminal. | jobId | compat_task (native tasks only) | PARTIAL / M | src/mcp/control-plane-tools.ts:76 |
| job_cancel | hidden | Request cooperative cancellation of one Agent Herder job. | jobId | compat_task (native tasks only) | PARTIAL / M | src/mcp/control-plane-tools.ts:82 |
| session_await | yes | Wait for any watched native Codex thread to finish a turn | sessionIds, includeMessages, afterSequence, timeoutMs | compat_task (native tasks only) | PARTIAL / M | src/mcp/control-plane-tools.ts:88 |
| event_list | yes | Replay Agent Herder domain events after a global sequence cursor | afterSequence, limit, uriPrefix, timeoutMs | — | MISSING / M | src/mcp/control-plane-tools.ts:95 |
| coordination_note_create | hidden | Publish a TTL coordination note | scope, authorSessionId, authorHarness, cwd, hostId, paths, kind, message, ttlSeconds | — | MISSING / L | src/mcp/control-plane-tools.ts:121 |
| coordination_note_list | hidden | List active coordination notes by scope | scope, cwd, hostId, path, authorSessionId, includeClosed | — | MISSING / L | src/mcp/control-plane-tools.ts:127 |
| coordination_note_get | hidden | Read one active coordination note by ID. | noteId | — | MISSING / L | src/mcp/control-plane-tools.ts:133 |
| coordination_ownership_read | yes | Read ownership questions from the existing coordination notes store | questionId, readerSessionId, scope, cwd, hostId, includeClosed | — | MISSING / L | src/mcp/control-plane-tools.ts:139 |
| coordination_ownership_answer | yes | Answer an ownership question that relates to your work and close it by default | questionId, answererSessionId, answer, close | — | MISSING / L | src/mcp/control-plane-tools.ts:145 |
| coordination_note_update | hidden | Edit your own coordination note | noteId, authorSessionId, kind, message, paths, ttlSeconds | — | MISSING / L | src/mcp/control-plane-tools.ts:151 |
| coordination_note_delete | hidden | Delete your own coordination note before TTL expiry | noteId, authorSessionId | — | MISSING / L | src/mcp/control-plane-tools.ts:157 |
| autopilot_set | yes | Enable, disable or read Agent Herder Autopilot for one session | action, harness, sessionId, cwd | automation | PARTIAL / L | src/mcp/control-plane-tools.ts:165 |
| resume_after | yes | Use action to select the operation; native ownership, permission and confirmation checks remain enforced | owner, dependencies, message, requestId, humanRequestId, expiresAt, action / owner, message, requestId, trigger, humanRequestId, expiresAt, action / waitId, action / waitId, owner, action | automation | PARTIAL / M | src/mcp/resume-after-tools.ts:44 |
| resume_after_status | hidden | Read pending dependency waits; this never resumes or starts a session. | waitId | automation | PARTIAL / M | src/mcp/resume-after-tools.ts:77 |
| resume_after_cancel | hidden | Cancel your own dependency wait without stopping any session. | waitId, owner | automation | PARTIAL / M | src/mcp/resume-after-tools.ts:82 |
| cadence_schedule | hidden | Durably wake this exact existing session: every 15m in hour one, 30m in hour two, then at :45 Europe/Moscow hourly | sessionId, requestId, message, harness | automation | PARTIAL / M | src/mcp/cadence-tools.ts:7 |
| cadence_status | hidden | Read durable cadence state, next wake time and last delivery result | scheduleId | automation | PARTIAL / M | src/mcp/cadence-tools.ts:11 |
| cadence_control | hidden | Stop this exact owner's cadence on explicit pause or goal completion | scheduleId, sessionId, action | automation | PARTIAL / M | src/mcp/cadence-tools.ts:15 |
| chatgpt_wake_binding_register | hidden | Register an explicit ChatGPT wake binding: bindingId + secret + a VALIDATED owner session (harness/sessionId must exist in the live registry) | bindingId, secret, owner, maxUses | — | MISSING / L | src/mcp/chatgpt-wake-tools.ts:32 |
| chatgpt_wake_binding_verify | hidden | Verify a ChatGPT wake binding with bindingId+secret and receive the validated bound owner exactly once per call against the binding use budget | bindingId, secret | — | MISSING / L | src/mcp/chatgpt-wake-tools.ts:59 |
| chatgpt_wake_await | hidden | Wait for one Agent Herder job to finish and deliver its terminal result to the bound ChatGPT workflow exactly once | bindingId, secret, jobId, timeoutMs | — | MISSING / L | src/mcp/chatgpt-wake-tools.ts:73 |
| human_request_create | hidden | Ask a human a question about an exact existing harness session | kind, harness, sessionId, cwd, marker, locator, contextRef, permissionRequestId, message, decisionRequestKey, recommendedChoiceId, choices, notify | human_request.create | PARTIAL / L | src/mcp/human-request-tools.ts:106 |
| human_request_resolve | hidden | Resolve a Human Request with only an opaque provider result reference | requestId, resolutionRef | — | MISSING / L | src/mcp/human-request-tools.ts:159 |
| human_request_resolve_interactive | hidden | Resolve a Human Request through MCP 2026-07-28 native input-required elicitation | requestId, resolutionRef | — | MISSING / L | src/mcp/human-request-tools.ts:168 |
| human_request_get | hidden | Read opaque Human Request lifecycle, routing metadata and its bound durable resume receipt when available. | requestId, includeAnswer | — | MISSING / L | src/mcp/human-request-tools.ts:192 |
| human_request_bind_notify_incident | hidden | Persist the opaque incident identifier returned by Notify for a Human Request with explicit notification routing. | requestId, incidentId | — | MISSING / L | src/mcp/human-request-tools.ts:244 |
| native_stock_case_async | yes | Admit one named frozen Admin stock-controller case as a durable-once Herder job | caseId, ownerSessionId | — | MISSING / L | src/mcp/background-tools.ts:16 |
| browser_wake | yes | Use async to select the operation; native ownership, permission and confirmation checks remain enforced | schema, worker, target, templateId, sourceRefs, runId, idempotencyId, deadlineMs, async / schema, worker, target, templateId, sourceRefs, runId, idempotencyId, deadlineMs, ownerSessionId, async | — | MISSING / L | src/mcp/background-tools.ts:27 |
| browser_wake_async | hidden | Run BrowserWorker wake as a Herder background job so long browser deadlines do not pin the MCP request. | schema, worker, target, templateId, sourceRefs, runId, idempotencyId, deadlineMs, ownerSessionId | — | MISSING / L | src/mcp/background-tools.ts:32 |
| session_convert_async | yes | Start a Herder-owned background session conversion and return immediately with a pollable job resource. | sessionId, from, to, projectPath, searchPaths, ownerSessionId | — | MISSING / L | src/mcp/background-tools.ts:40 |
| watch_url | yes | Read a configured URL revision or wait up to 50 seconds for it to change | url, revision, timeoutMs | — | MISSING / L | src/mcp/url-watch.ts:9 |
| human_messages | yes | Read original accepted goal messages with citation identifiers, author and time | harness, sessionId, cwd / envelope | — | MISSING / M | src/mcp/coordinator-tools.ts:67 |
| project_memory | yes | Read a shared project document or replace it with an atomic revision check | project, action / project, action, ifMatch, text | — | MISSING / M | src/mcp/coordinator-tools.ts:86 |
| worker | yes | List project assignments, update their coordinator-declared state and PRs, resolve or reopen | project, action / project, harness, sessionId, action, state, prs / project, harness, sessionId, action | — | MISSING / M | src/mcp/coordinator-tools.ts:124 |
| message_reaction | yes | Record or read acknowledgements for a worker message | project, harness, sessionId, messageId, ack | — | MISSING / M | src/mcp/coordinator-tools.ts:209 |
| project_digest | yes | Hold project updates until human activity goes quiet | project, action, quietMs / project, action, id, text / project, action, batchId, send | — | MISSING / M | src/mcp/coordinator-tools.ts:245 |
| list_agents | yes | Historical/session browsing | harness, status, limit, maxAge, folder, hostId, includeLastMessage | sessions.list / inventory | PARTIAL / M | src/mcp/session-tools.ts:479 |
| audit_worktrees | yes | Read-only Git worktree audit: dirty files, lock/PID state, and Claude/Codex/OpenCode/ZCode processes whose cwd is inside each worktree. | repoPath, includeClean | — | MISSING / M | src/mcp/session-tools.ts:508 |
| model_quotas | yes | Read current GLM Coding Plan, MiniMax Token Plan and local Codex usage allowances | — | adapter quota reader | PARTIAL / M | src/mcp/session-tools.ts:509 |
| agent_info | hidden | Read a session with its latest user and assistant messages by default | sessionId, harness, hostId, view, beforeMessageId, cursor, fullText, limit | session.context / resolve | PARTIAL / M | src/mcp/session-tools.ts:516 |
| session_identity | hidden | Read your own session identity (name, native id, harness and workspace) when sessionId is omitted, using native caller metadata supplied by the MCP client | sessionId, harness, name, announce | session.context / resolve | PARTIAL / M | src/mcp/session-tools.ts:622 |
| rename_session | hidden | Rename one existing session in place: the native title of the same session changes | sessionId, harness, hostId, title, project, goal, stage | — | MISSING / M | src/mcp/session-tools.ts:668 |
| find_parent | hidden | Find the native parent session of an agent session. | sessionId, harness | — | MISSING / M | src/mcp/session-tools.ts:774 |
| list_children | hidden | List the native child sessions of an agent session. | sessionId, harness | — | MISSING / M | src/mcp/session-tools.ts:778 |
| export_transcript | yes | Use async to select the operation; native ownership, permission and confirmation checks remain enforced | sessionId, harness, async / sessionId, harness, ownerSessionId, async | export | PARTIAL / M | src/mcp/session-tools.ts:786 |
| export_transcript_async | hidden | Export a raw adapter-owned transcript as a Herder background job. | sessionId, harness, ownerSessionId | export | PARTIAL / M | src/mcp/session-tools.ts:792 |
| set_session_target | yes | Override the work machine and/or work directory of an already live session | sessionId, harness, hostId, cwd | — | MISSING / M | src/mcp/session-tools.ts:802 |
| send_message | hidden | Send a message to an agent and wait up to 30 seconds for new visible assistant text | awaitMs, humanCitations, attachments, inputId, humanRequested, sessionId, harness, hostId, message, fromSessionId, fromHarness, meshSender, mode / target, sender, inputId, message, attachments | deliver | PARTIAL / M | src/cdp-chat-mcp.ts:64 |
| create_session | yes | Use variant to select the operation; native ownership, permission and confirmation checks remain enforced | reasoningEffort, taskClass, latencySensitive, sourceSessions, sourceSessionId, sourceHarness, harness, name, cwd, hostId, model, effort, thinkingBudget, permissionMode, serviceTier, variant / inputId, harness, name, cwd, model, reasoningEffort, taskClass, latencySensitive, serviceTier, project, projectReadinessContract, projectReadiness, variant | create | PARTIAL / M | src/mcp/session-tools.ts:881 |
| new_or_resume | hidden | Reuse the exact named session for harness+CWD or create it, then deliver one message | reasoningEffort, taskClass, latencySensitive, sourceSessions, sourceSessionId, sourceHarness, harness, name, cwd, hostId, model, effort, thinkingBudget, permissionMode, serviceTier, inputId, fallbackModels, humanRequested, message, mode | create | PARTIAL / M | src/mcp/session-tools.ts:904 |
| deliver | yes | Deliver a message to an agent | humanCitations, effort, project, reasoningEffort, taskClass, latencySensitive, serviceTier, attachments, inputId, sourceSessions, sourceSessionId, sourceHarness, sessionId, harness, hostId, name, cwd, message, create, activation, mode, model, deliverIn, deliverAt / target, sender, inputId, message, attachments | deliver | PARTIAL / M | src/mcp/session-tools.ts:920 |
| stop_agent | hidden | Stop / abort a running agent session | sessionId, harness, hostId, inputId | stop | PARTIAL / M | src/mcp/session-tools.ts:956 |
| respond_permission | yes | Respond to a pending permission request (allow/deny) | sessionId, harness, permissionId, response, remember | permission.respond | PARTIAL / M | src/mcp/session-tools.ts:970 |
| session_settings | yes | Read one loaded Codex thread's native model, reasoning effort, tier, sandbox and approval policy. | sessionId, harness, hostId | configure | PARTIAL / M | src/mcp/session-tools.ts:981 |
| get_service_tier | hidden | Read the observed Fast/Normal service tier of one exact existing Codex session | sessionId, harness, hostId | — | MISSING / M | src/mcp/session-tools.ts:1017 |
| set_service_tier | hidden | Set Fast or Normal for subsequent turns of one exact existing Codex session, preserving its model and reasoning effort | sessionId, harness, hostId, serviceTier | — | MISSING / M | src/mcp/session-tools.ts:1021 |
| set_permissions | yes | Set permissions for an agent | sessionId, harness, allowedTools, mode | configure | PARTIAL / M | src/mcp/session-tools.ts:1025 |
| resume_agent | yes | Resume a stopped agent session | humanRequested, sessionId, harness, message | resume | PARTIAL / M | src/mcp/session-tools.ts:1031 |
| change_model | hidden | Change the AI model for a harness | sessionId, harness, model | configure | PARTIAL / M | src/mcp/session-tools.ts:1038 |
| list_models | hidden | List available AI models for each harness. | harness | discover.models (schema only) | PARTIAL / M | src/mcp/session-tools.ts:1055 |
| session_queue_processing_get | hidden | Read the exact native ZCode queue state on its owner | hostId, harness, sessionId | — | MISSING / M | src/mcp/session-tools.ts:1064 |
| session_queue_processing_resume | hidden | Explicitly resume processing an already accepted native ZCode queue after exact owner, queue revision, HumanStop, permission, and automation-hold checks | hostId, harness, sessionId, inputId, expectedRevision | — | MISSING / M | src/mcp/session-tools.ts:1075 |
| agent_herder_search | hidden | Search opted-in conversation history indexed locally on this Herder host | query, mode, harnesses, from, to, project, limit | search | PARTIAL / L | src/mcp/rag-tools.ts:7 |
| s21_lease_status | yes | Read-only S21 ownership on server-100: exact harness/session link, system origin, or honest legacy/unavailable state | — | resource / session.workspace | PARTIAL / M | src/mcp/resource-ownership-tools.ts:5 |
| project_release_lease | hidden | Compatibility facade for project release ownership | action, cwd, owner, ttlSeconds, deploymentTarget, token, fence | resource / session.workspace | PARTIAL / M | src/mcp/project-release-tools.ts:104 |
| project_integration | hidden | Inspect durable last-worker integration follow-up and project worktrees | action, cwd, target, owner, token, fence, integrationId, path, expectedHead, blockers, verification | — | MISSING / L | src/mcp/project-release-tools.ts:111 |
| list_active_sessions_local | hidden | Read this owner current materialized active inventory | — | sessions.list / inventory | PARTIAL / M | src/mcp/active-session-tools.ts:13 |
| list_active_sessions | hidden | One fast current active session list across ALL configured computers by default | hostId, runtimeHostId, harness, limit, offset | sessions.list / inventory | PARTIAL / M | src/mcp/active-session-tools.ts:14 |
| session_workspaces_declare | hidden | Declare where this session changes code, separately from its GUI/runtime host | runtimeHostId, harness, nativeSessionId, workspaces, mode, expectedVersion, observedAt | resource / session.workspace | PARTIAL / M | src/session-workspaces-tools.ts:8 |
| session_workspaces_get | hidden | Read the durable declared/observed code work areas for an exact runtime host, harness and native session ID | runtimeHostId, harness, nativeSessionId | resource / session.workspace | PARTIAL / M | src/session-workspaces-tools.ts:12 |
| session_search_local | hidden | Search this host persisted session titles and message words in its FTS5 mirror | query, harnesses, limit | search | PARTIAL / L | src/mcp/session-search-tools.ts:13 |
| session_search | hidden | Search indexed persisted session titles and message words on configured computers in parallel | query, harnesses, limit, hostId | search | PARTIAL / L | src/mcp/session-search-tools.ts:14 |
| mesh_snapshot | yes | Read-only native host/session/current-project snapshot | limit | sessions.list / inventory | PARTIAL / L | src/mesh/register-tools.ts:17 |
| mesh_deliver | hidden | Compatibility delivery endpoint for one exact native session on this host | target, sender, inputId, message, attachments | deliver | PARTIAL / L | src/mesh/register-tools.ts:18 |
| mesh_discover | hidden | Discover registered native mesh peers through the existing authenticated fleet transport, with compact partial host receipts. | limit | discover.nodes / instances | PARTIAL / L | src/mesh/register-tools.ts:30 |
| mesh_route | hidden | Compatibility route for older callers | target, sender, inputId, message, attachments | deliver | PARTIAL / L | src/mesh/register-tools.ts:31 |
| workspace_probe | hidden | Verify a directory on this actual host; returns canonical path and host identity | cwd | — | MISSING / M | src/mesh/workspace-tools.ts:32 |
| workspace_locate | hidden | Locate one project directory across the fleet machines: every reachable host answers whether it holds this exact path, with its own canonical path | cwd | — | MISSING / M | src/mesh/workspace-tools.ts:33 |
| workspace_reserve | hidden | Reserve paths on this workspace host for a fully addressed session | owner, cwd, paths, ttlSeconds | resource / session.workspace | PARTIAL / M | src/mesh/workspace-tools.ts:54 |
| workspace_owners | hidden | Read current owners on this actual host and path, without transcript bodies. | cwd | resource / session.workspace | PARTIAL / M | src/mesh/workspace-tools.ts:61 |
| workspace_declare | hidden | Declare actual work host and directory, separately from native launch host/CWD | sessionId, harness, hostId, cwd, ttlSeconds | resource / session.workspace | PARTIAL / M | src/mesh/workspace-tools.ts:64 |
| workspace_status | hidden | Read declared actual workspace and current host-owned reservations | sessionId, harness | resource / session.workspace | PARTIAL / M | src/mesh/workspace-tools.ts:70 |
| workspace_activity | hidden | Before editing the declared workspace, reserve exact paths and check conflicts on the actual workspace host | sessionId, harness, paths, ttlSeconds | — | MISSING / M | src/mesh/workspace-tools.ts:76 |
| workspace_release | hidden | Clear this session workspace declaration | sessionId, harness | resource / session.workspace | PARTIAL / M | src/mesh/workspace-tools.ts:83 |
| automation_disarm | yes | Hold or release the owner-level automation lever on this node | mode, disarmed, workKeys, records, reason, decisionId, source, token | automation | PARTIAL / M | src/mesh/fleet-node.ts:28 |
| fleet_policy_revisions | yes | Read the applied revision of the policy of the launch on every node of the fleet | — | — | MISSING / L | src/mesh/fleet-node.ts:56 |
| settings | yes | Read or change the settings of the herder on this node: the environment file and the configuration of the fleet node | op, entity, key, value, ifMatch, historyId | configure | PARTIAL / M | src/mesh/fleet-node.ts:70 |
| fleet_session_page | yes | Read one page of the existing local session metadata snapshot, with native IDs, observation time and partial state | cursor, limit | sessions.list / inventory | PARTIAL / L | src/mesh/fleet-node.ts:88 |
| fleet_create_session | hidden | Create one local empty session with a durable exact intent identity | inputId, harness, name, cwd, model, reasoningEffort, taskClass, latencySensitive, serviceTier, project, projectReadinessContract, projectReadiness | create | PARTIAL / L | src/mesh/fleet-node.ts:99 |
| fleet_node_info | yes | Read actual local Herder host/user identity and configured session-creation capability; project readiness is an explicit host-owned scoped preflight. | project | discover.nodes / instances | PARTIAL / L | src/mesh/fleet-node.ts:155 |
| stop | yes | Stop one exact session by target {sessionId,harness?,hostId?}; uses existing native and remote ownership checks. | target | stop | PARTIAL / M | src/mcp/tool-consolidation.ts:210 |
| rename | yes | Rename one exact session by target {sessionId,harness?,hostId?}, title?, goal?, stage?, project?; preserves native ownership and metadata rules. | target, title, goal, project, stage | — | MISSING / M | src/index.ts:721 |
| session_info | yes | Read a session: default includes latest user and assistant messages; view=compact omits history | sessionId, harness, hostId, view, beforeMessageId, cursor, fullText, limit, detail / sessionId, harness, name, announce, detail | session.context / resolve | PARTIAL / M | src/mcp/tool-consolidation.ts:32 |
| list_sessions | yes | Use scope to select the operation; native ownership, permission and confirmation checks remain enforced | harness, status, limit, maxAge, folder, hostId, includeLastMessage, scope / hostId, runtimeHostId, harness, limit, offset, scope / cursor, limit, scope / limit, scope / project, scope | sessions.list / inventory | PARTIAL / M | src/mcp/tool-consolidation.ts:36 |
| search | yes | Use scope to select the operation; native ownership, permission and confirmation checks remain enforced | query, mode, harnesses, from, to, project, limit, scope / query, harnesses, limit, hostId, scope | search | PARTIAL / L | src/mcp/tool-consolidation.ts:44 |
| model | yes | Use action to select the operation; native ownership, permission and confirmation checks remain enforced | harness, action / sessionId, harness, model, action | configure | PARTIAL / M | src/mcp/tool-consolidation.ts:48 |
| service_tier | yes | Use action to select the operation; native ownership, permission and confirmation checks remain enforced | sessionId, harness, hostId, action / sessionId, harness, hostId, serviceTier, action | — | MISSING / M | src/mcp/tool-consolidation.ts:52 |
| session_queue | yes | Use action to select the operation; native ownership, permission and confirmation checks remain enforced | hostId, harness, sessionId, action / hostId, harness, sessionId, inputId, expectedRevision, action | — | MISSING / M | src/mcp/tool-consolidation.ts:56 |
| job | yes | Use action to select the operation; native ownership, permission and confirmation checks remain enforced | limit, action / jobId, action | compat_task (native tasks only) | PARTIAL / M | src/mcp/tool-consolidation.ts:60 |
| coordination_note | yes | Use action to select the operation; native ownership, permission and confirmation checks remain enforced | scope, authorSessionId, authorHarness, cwd, hostId, paths, kind, message, ttlSeconds, action / scope, cwd, hostId, path, authorSessionId, includeClosed, action / noteId, action / noteId, authorSessionId, kind, message, paths, ttlSeconds, action / noteId, authorSessionId, action | — | MISSING / L | src/mcp/tool-consolidation.ts:65 |
| cadence | yes | Use action to select the operation; native ownership, permission and confirmation checks remain enforced | sessionId, requestId, message, harness, action / scheduleId, action / scheduleId, sessionId, action | automation | PARTIAL / M | src/mcp/tool-consolidation.ts:77 |
| human_request | yes | Use action to select the operation; native ownership, permission and confirmation checks remain enforced | kind, harness, sessionId, cwd, marker, locator, contextRef, permissionRequestId, message, decisionRequestKey, recommendedChoiceId, choices, notify, action / requestId, resolutionRef, action / requestId, includeAnswer, action / requestId, incidentId, action | human_request.create | PARTIAL / L | src/mcp/tool-consolidation.ts:83 |
| workspace | yes | Declare a workspace first; reserve file paths separately using action=reserve with owner, cwd and paths | cwd, action / owner, cwd, paths, ttlSeconds, action / sessionId, harness, hostId, cwd, ttlSeconds, action / runtimeHostId, harness, nativeSessionId, workspaces, mode, expectedVersion, observedAt, action / sessionId, harness, action / sessionId, harness, paths, ttlSeconds, action / runtimeHostId, harness, nativeSessionId, action | resource / session.workspace | PARTIAL / M | src/mcp/tool-consolidation.ts:90 |
| chatgpt_wake | yes | Use action to select the operation; native ownership, permission and confirmation checks remain enforced | bindingId, secret, owner, maxUses, action / bindingId, secret, action / bindingId, secret, jobId, timeoutMs, action | — | MISSING / L | src/mcp/tool-consolidation.ts:146 |
| session_lineage | yes | Use action to select the operation; native ownership, permission and confirmation checks remain enforced | sessionId, harness, action | — | MISSING / M | src/mcp/tool-consolidation.ts:151 |

### Additional literal registrations outside the default fixture

38 distinct literal tool names across the other registry paths. Availability depends on bindings and capabilities.

|TS name|Availability|Purpose|Arguments|Rust counterpart|Parity / size|TS evidence|
|---|---|---|---|---|---|---|
| cdp_download_media | conditional | Download one fixture attachment of an allowlisted MIME and size into the confined media root. | chatRef, messageRef, mediaRef, outputDir | — | MISSING / M | src/mcp/cdp-tools.ts:41 |
| cdp_edit_message | conditional | Edit one fixture message only with exact confirmation EDIT_MESSAGE, one-shot idempotency, and an expected version or old-text guard. | chatRef, messageRef, text, confirmation, idempotencyKey, expectedVersion, expectedText | — | MISSING / M | src/mcp/cdp-tools.ts:40 |
| cdp_export_chat | conditional | Export only a fixture-bound chat with bounded message count and UTF-8 byte output. | chatRef, format, maxMessages | — | MISSING / M | src/mcp/cdp-tools.ts:38 |
| cdp_export_chat_async | conditional | Export one ChatGPT chat as a Herder background job. | chatRef, maxSegments, ownerSessionId | — | MISSING / M | src/mcp/cdp-tools.ts:57 |
| cdp_export_visible_chats | conditional | Best-effort export of all currently visible non-protected ChatGPT conversations | maxChats, maxSegmentsPerChat | — | MISSING / M | src/mcp/cdp-tools.ts:58 |
| cdp_export_visible_chats_async | conditional | Export all currently visible ChatGPT conversations as a Herder background job. | maxChats, maxSegmentsPerChat, ownerSessionId | — | MISSING / M | src/mcp/cdp-tools.ts:59 |
| cdp_import_account_export | conditional | Copy a downloaded ChatGPT account-export ZIP into the local archive and create a source-format manifest without converting chat content. | sourcePath | — | MISSING / M | src/mcp/cdp-tools.ts:47 |
| cdp_import_account_export_async | conditional | Import a downloaded ChatGPT account-export ZIP as a Herder background job. | sourcePath, ownerSessionId | — | MISSING / M | src/mcp/cdp-tools.ts:48 |
| cdp_list_account_exports | conditional | List imported ChatGPT account-export ZIP archives and aggregate entry categories without exposing chat text. | limit | — | MISSING / M | src/mcp/cdp-tools.ts:49 |
| cdp_list_chats | conditional | List page-visible chats by explicit unread, observable working, or UTC-recent semantics with bounded pagination. | view, limit, cursor | — | MISSING / M | src/mcp/cdp-tools.ts:36 |
| cdp_new_chat | conditional | Create exactly one disposable chat on the owned authenticated page without submitting a prompt. | confirmation, idempotencyKey, title | — | MISSING / M | src/mcp/cdp-tools.ts:35 |
| cdp_reconcile_known_routes | conditional | Materialize local Markdown and HTML from all already captured ChatGPT /c/.. | — | — | MISSING / M | src/mcp/cdp-tools.ts:53 |
| cdp_reconcile_known_routes_async | conditional | Reconcile all captured ChatGPT routes as a Herder background job. | ownerSessionId | — | MISSING / M | src/mcp/cdp-tools.ts:54 |
| cdp_reconcile_visible_chats | conditional | Materialize local Markdown and HTML from already captured ChatGPT history snapshots for the currently visible chats | maxChats | — | MISSING / M | src/mcp/cdp-tools.ts:60 |
| cdp_reconcile_visible_chats_async | conditional | Reconcile currently visible captured ChatGPT chats as a Herder background job. | maxChats, ownerSessionId | — | MISSING / M | src/mcp/cdp-tools.ts:61 |
| cdp_request_account_export | conditional | Request ChatGPT's official account-data ZIP | confirmation | — | MISSING / M | src/mcp/cdp-tools.ts:45 |
| cdp_request_account_export_async | conditional | Start the ChatGPT official account-export request as a Herder job and return immediately with a durable job reference. | confirmation, ownerSessionId | — | MISSING / M | src/mcp/cdp-tools.ts:46 |
| cdp_search_chat | conditional | Search page-visible chat titles and message text using one fresh owned-page snapshot. | query, limit | — | MISSING / L | src/mcp/cdp-tools.ts:37 |
| cdp_send_message | conditional | Send one fixture message only with exact confirmation SEND_MESSAGE and a one-shot idempotency gate. | chatRef, text, confirmation, idempotencyKey | — | MISSING / M | src/mcp/cdp-tools.ts:39 |
| common_settings_notice | conditional | Tell this node that the document of the common settings moved | revision | — | MISSING / L | src/common-settings/tools.ts:70 |
| common_settings_opt_in | conditional | Set whether this node takes the common settings of the owner of the document | enabled | — | MISSING / L | src/common-settings/tools.ts:86 |
| common_settings_read | conditional | Read the document of the common settings that this node holds | — | — | MISSING / L | src/common-settings/tools.ts:43 |
| common_settings_restore | conditional | Put the local values of this node back after the common document replaced them | — | — | MISSING / L | src/common-settings/tools.ts:94 |
| common_settings_status | conditional | Read the state of the common settings of this node: whether it takes them, the revision it holds, when it applied it and the deviations it holds | — | — | MISSING / L | src/common-settings/tools.ts:61 |
| dot_send | conditional | Send one text message to the bound ChatGPT Dot room through UserIO MV3, then perform bounded readback | text, replyTo, entities | — | MISSING / M | src/mcp/userio-dot-tools.ts:41 |
| dot_snapshot | conditional | Read the bound ChatGPT Dot room through the existing UserIO MV3 extension | after | — | MISSING / M | src/mcp/userio-dot-tools.ts:36 |
| download_media | conditional | Download one fixture attachment of an allowlisted MIME and size into the confined media root. | chatRef, messageRef, mediaRef, outputDir | — | MISSING / M | src/cdp-chat-mcp.ts:79 |
| edit_message | conditional | Edit one fixture message only with exact confirmation EDIT_MESSAGE, one-shot idempotency, and an expected version or old-text guard. | chatRef, messageRef, text, confirmation, idempotencyKey, expectedVersion, expectedText | — | MISSING / M | src/cdp-chat-mcp.ts:70 |
| export_chat | conditional | Export only a fixture-bound chat with bounded message count and UTF-8 byte output. | chatRef, format, maxMessages | — | MISSING / M | src/cdp-chat-mcp.ts:59 |
| export_visible_chats | conditional | Best-effort export of all currently visible non-protected ChatGPT conversations | maxChats, maxSegmentsPerChat | — | MISSING / M | src/cdp-chat-mcp.ts:100 |
| import_account_export | conditional | Copy a downloaded ChatGPT account-export ZIP into the local archive and create a source-format manifest without converting chat content. | sourcePath | — | MISSING / M | src/cdp-chat-mcp.ts:90 |
| list_account_exports | conditional | List imported ChatGPT account-export ZIP archives and aggregate entry categories without exposing chat text. | limit | — | MISSING / M | src/cdp-chat-mcp.ts:91 |
| list_chats | conditional | List page-visible chats by explicit unread, observable working, or UTC-recent semantics with bounded pagination. | view, limit, cursor | — | MISSING / M | src/cdp-chat-mcp.ts:50 |
| new_chat | conditional | Create exactly one disposable chat on the owned authenticated page without submitting a prompt. | confirmation, idempotencyKey, title | — | MISSING / M | src/cdp-chat-mcp.ts:45 |
| reconcile_known_routes | conditional | Materialize local Markdown and HTML from all already captured ChatGPT /c/.. | — | — | MISSING / M | src/cdp-chat-mcp.ts:97 |
| reconcile_visible_chats | conditional | Materialize local Markdown and HTML from already captured ChatGPT history snapshots for the currently visible chats | maxChats | — | MISSING / M | src/cdp-chat-mcp.ts:101 |
| request_account_export | conditional | Request ChatGPT's official account-data ZIP | confirmation | — | MISSING / M | src/cdp-chat-mcp.ts:89 |
| search_chat | conditional | Search page-visible chat titles and message text using one fresh owned-page snapshot. | query, limit | — | MISSING / L | src/cdp-chat-mcp.ts:55 |

The unprefixed CDP entries above belong to the separate CDP chat MCP server in `src/cdp-chat-mcp.ts`. Exclude those 12 from the Herder denominator: 109 baseline + 26 optional literal names = 135 identified Herder names. The optional inventory is source-derived; the 50-tool projection is a measured fixture result. Host policy can change discovery at request time (`src/mcp/catalog-policy.ts:42`).

## Harness and service matrix

DONE below denotes the specific bounded capability in that row. Full harness parity includes lifecycle, control, models, transcripts, recovery and real-client verification.

|TS surface|Rust status / remaining size|Evidence and consequence|
|---|---|---|
|Codex, app-server, owned provider|PARTIAL / L|Native create, control, inventory and recovery in `crates/herder/src/adapters/codex/{create,control,inventory,recovery}.rs`; owner selects the native path in `owner_launch.rs:364`. Live metadata works. Model discovery and web history remain open.|
|Claude file discovery / historical sessions|PARTIAL / M|TS file adapter in `src/adapters/claude.ts`; Claude owner calls an external AHAP program (`scoped_profile.rs:477`, `src/ahap-claude-runner.ts:47`). No independent Rust historical inventory for arbitrary Claude homes verified.|
|Claude SDK owned turns|PARTIAL / L|Rust receipt/readback specialization at `adapters/ahap_opencode.rs:1025`; the SDK query, input stream and model switch belong to `src/adapters/claude-sdk.ts:58,328`. See plan below.|
|OpenCode|PARTIAL / M|Native owner selected by `owner_launch.rs:651`; direct CRUD/read and recovery in `owner_native_opencode.rs:223,288`. Reader parses remote previous cursor but does not take it on the next call (`adapters/opencode/read.rs:337–374`).|
|ZCode|PARTIAL / L|Native create and message read in `adapters/zcode/create.rs:51`, `read.rs:161`; AHAP queue regression in `ahap_opencode.rs:1560`. Full workspace lifecycle, config models, history and cold continuation require parity checks against `src/adapters/zcode-*.ts`.|
|Qoder|MISSING / L|TS `src/adapters/qoder.ts`; no owner kind in `scoped_profile.rs:449` or Rust adapter.|
|Fast Agent|MISSING / L|TS `src/adapters/fast-agent.ts`; same owner registry. Include explicit model configuration.|
|Hermes|MISSING / L|TS `src/adapters/hermes/adapter.ts`; same owner registry.|
|ACP|MISSING / L|TS `src/adapters/acp.ts`; no generic ACP owner in Rust. AHAP and ACP have different contracts.|
|ChatGPT / CDP / UserIO|PARTIAL / L|Rust `adapters/chatgpt/{mod,native}.rs`, shared `adapters/browser`, owner validation `scoped_profile.rs:450`. Full TS account archive, wake and history surfaces are distinct registry rows.|
|Z.ai / CDP / UserIO|PARTIAL / M|Rust `adapters/zai/{native,chrome_tests}.rs`, browser profile binding at the same owner boundary. Fleet and browser acceptance for installed artifacts remains open.|
|Generic browser-chat|PARTIAL / L|Shared Rust browser port and page scripts cover named products. No generic browser-chat owner kind corresponding to `src/adapters/browser-chat.ts`.|
|MiniMax Code|MISSING / L|TS `src/adapters/minimax-code-{active,control,store}.ts`; no Rust owner kind, turn controller or equivalent native-thread store found.|
|HTTP MCP, OAuth and Claude connector|PARTIAL / L|Router builds MCP at `crates/herder-http/src/lib.rs:190–206`. Launcher `main.rs:9–49` denies all requests. Protected stdio profiles cannot be substituted for per-connection OAuth grants.|
|Dashboard and HTTP API|MISSING / L|TS UI entry `src/web-ui/main.tsx` and `src/web/server.ts:1238` serve session, history, composer, queue, quota, settings, coordinator, autopilot and fleet surfaces. Rust HTTP router exposes MCP only. Existing static UI assets could be reused if their HTTP and event contracts survive.|
|Unfinished-session launcher / autopilot|PARTIAL / L|Native Codex policy in `adapters/codex/autopilot.rs` and durable rules in `application/scoped_stop/session_autopilot.rs`; TS sweeps and eligibility in `src/autopilot/unfinished-session-launcher.ts`. Need restart-safe cross-harness selection, quotas, exclusions and disarm.|
|Coordination notes and ownership answers|MISSING / M|TS definitions at `src/mcp-tools/definitions.ts:430–437`; resource claims do not implement TTL notes, owner-edit checks and automatic delivery-time injection.|
|Fleet / mesh / peer transport|PARTIAL / L|Rust typed target, sender and idempotency envelope in `mcp/catalog.rs:10–28`; multi-profile aggregation in `owner_multi.rs`; TS peers probe advertised names in `src/mcp/catalog-policy.ts:15–30`. Prove remote identity, ACL and deduplication through the actual connector.|
|Resume-after / cadence|PARTIAL / M|Native `AutomationRule` and `application/scoped_stop/{wait_automation,wait_sources,automation_driver}.rs` cover durable waits. Validate TS dependency capture, timezone, cancellation and exactly one wake after reboot.|
|Quota, service tier and effort|PARTIAL / L|Rust quota cache in `application/models.rs:54–95`; configure parser accepts exactly three patch shapes (`application/settings.rs:25`). TS service-tier actions at `src/mcp/session-tools.ts:1017`; no equivalent end-to-end tier and effort selection proved.|
|Human request|PARTIAL / L|Native public action is create only (`mcp/catalog.rs:124`); conditional compat task answer is scoped to upstream tasks. TS resolves requests, records answers and binds incidents. Prove the same caller receives the answer after restart.|
|Settings store / policy revision|PARTIAL / L|TS compare-and-swap and rollback in `src/mesh/fleet-node.ts:70`; Rust revision-aware parser `application/settings.rs:49`. Node and instance endpoints plus a session model cover only a fraction of the web store.|
|Release, deploy and rollback|PARTIAL / L|Native binaries and compat packaging in `deploy/fleet/build-v1-core.py:126–162`; that builder also bundles Node and four JS AHAP runners at lines 49–53. Install, auth, per-platform boot, downgrade and state compatibility require a rehearsal.|
|Model projection unit boundary|DONE / —|Five tests passed in `application::models::tests`. They use a fixture reader and prove validation and quota caching only.|
|Codex rollout byte-boundary paging|DONE / —|`crates/codex-rollout-page/src/main.rs:160` passed its append-between-pages test. Integration with the HTTP view remains open.|

Rust file references without a prefix above are relative to `crates/herder/src`; owner modules are in `bin/herder_native_stdio/`.

## Running and isolated evidence

On server-100, two existing native processes resolved via procfs to `~/herder-artifacts/releases/herder-central-4e46771ba55c-nested-r2/fixture/herder_native_stdio`; the translator resolved to `~/herder-artifacts/releases/herder-v1-userio-lazy-cebecc13/fixture/herder-compat`. The connected native MCP returned four nodes (100, 44, MacBook Pro, 88). Its scoped Codex session list returned 62 records; private session contents are omitted. Live `discover(models, codex-local)` returned exactly `{"code":"unsupported","effect":"none","message":"operation is not connected"}`. This validates the connected owner read path; process naming alone cannot establish the Claude connector's upstream.

Both audit binaries built with `cargo build --locked --manifest-path crates/<crate>/Cargo.toml --bin <binary>` for herder/herder_native_stdio and herder-compat/herder-compat. The repository has four independent manifests. The root build reported no Cargo.toml. No cache workaround was necessary. The translator spawned the explicitly selected binary via HERDER_NATIVE_COMMAND, negotiated 2026-07-28 upstream, and accepted MCP 2025-06-18 downstream (`herder-compat/src/main.rs:10–33`, `acceptance/compat/README.md:8`).

Separate launches of the worktree binary and installed binary without owner arguments each advertised the same 14 tools. All five calls returned the unsupported/effect-none object quoted above. A second worktree launch used a newly bootstrapped owner DB, gate, synthetic OpenCode AHAP peer, private HOME under the user runtime directory and an ephemeral loopback port. The peer answered inventory with an empty array and supplied no successful native creation. An initial temporary root under the worktree failed its ancestor permission check; no permissions were changed. The owner launch advertised 15 names including compat_task.

Exact owner-run structuredContent by call follows. The caller sent nodes, list, context(session_ref=audit), create(instance_ref=audit, prompt=audit, request_key=audit-create), and deliver(session_ref=audit, mode=queue, message=audit, request_key=audit-send). Last row reads the returned task. The empty owner can list its inventory; the unknown session cannot be read or sent to. Creation was accepted, then reported create_not_sent.

**discover**

```json
{"complete":true,"nodes":[{"node_ref":"audit-node"}],"scope":"configured_owner_instance"}
```

**sessions**

```json
{"complete":true,"limitations":[],"native_coverage_complete":true,"next_cursor":null,"scope":"authorized_registered_sessions","sessions":[]}
```

**session**

```json
{"code":"unauthorized","correction":"Укажите session_ref из разрешённого списка или точный native session ID из того же owner scope.","effect":"none","expected":"Проверенный principal и зарегистрированная привязка сессии.","message":"Нет доступа к этой сессии или экземпляру."}
```

**create**

```json
{"native_task":true,"status":"working","task_ref":"create-operation:26c8d2b4fd8d5c64bec3784ff5f3b523"}
```

**deliver**

```json
{"code":"session_grant_required","effect":"none"}
```

**compat_task**

```json
{"createdAt":"2026-11-29T18:28:59Z","lastUpdatedAt":"2026-11-29T18:28:59Z","result":{"content":[{"text":"{\"code\":\"create_not_sent\",\"create\":{\"effect\":\"none\"},\"prompt\":{\"effect\":\"none\"}}","type":"text"}],"isError":true,"resultType":"complete","structuredContent":{"code":"create_not_sent","create":{"effect":"none"},"prompt":{"effect":"none"}}},"resultType":"complete","status":"completed","taskId":"create-operation:26c8d2b4fd8d5c64bec3784ff5f3b523","ttlMs":null}
```

## Three branch deltas and Rust implementation plan

1. **Live models.** Compared `origin/main...origin/hx/models-live` (tip `ce2f28ba`). The branch's `src/model-catalog/cache.ts` coalesces concurrent reads per adapter, expires them after 60 seconds, aborts at 2.5 seconds and stamps `observedAtMs`. Rust `application/models.rs` validates provider-supplied instance and model IDs and preserves absent limits. Its only concrete ModelCatalogReader implementation found here is a test fixture. The quota cache is separate. The owner does not dispatch discover.models to live readers; the live Codex response is reproduced above. A hardcoded **public Rust catalog** was not observed either. Extend this module with observation/source/error types, an injected clock, pure freshness and merge decisions; add instance readers under `adapters/{codex,opencode}` and a Claude AHAP model-read command. Codex must consume every native model/list page, rejecting repeated cursors; OpenCode must read /model; Claude must call supportedModels() on its owned SDK query. ZCode and Fast Agent must read only explicit config with source=config. Qoder must return unavailable when logged out. Never infer models from historic sessions. Fan out in the owner application with independent deadlines and single-flight refresh. Test two Codex pages, duplicate IDs, source attribution, stale/force refresh, replacement profile, timeout with successful siblings, absent config and unauthenticated Qoder. Assert the serialized timestamp field against the branch's consumer schema.
2. **Older history.** Compared `origin/main...origin/hx/history-scroll` (tip `1b1727a1`). The branch binds cursor to the snapshot prefix, checks progress and scope, deduplicates by event ID and measures the viewport around prepend. Rust Codex rollout CLI seeks backwards across appends; the owner read surface has a different cursor contract. Native OpenCode parses previous/next from the provider but the reader accepts no previous cursor. AHAP recent/messages (including Claude and ZCode) reject a cursor, limit to 200 messages, return null continuation and explicitly mark completeness false (`owner_reads.rs:191–219`). The scoped message path also rejects supplied cursors (`application/scoped_stop/mcp_read.rs:95`). Add a pure scoped page/cursor type in `domain/transcript.rs` with direction, immutable boundary, source identity, deduplication and terminal exhaustion. Propagate it through `mcp_read.rs`, `owner_reads.rs`, native reader ports and the Rust HTTP transcript route. Reuse the Codex byte reader; pass OpenCode's prior cursor, freeze the Claude JSONL prefix and ZCode native transcript revision. Fail explicitly on rewritten snapshots. Serve static UI with the history-scroll client behavior. Table-test all four readers with appends, rewrites, duplicate boundary IDs, foreign cursor and exhausted page; a browser test must keep the same first visible message and pixel offset during prepend.
3. **Claude owned SDK stream.** Commit `40ab1921` is in main. The separate `origin/hx/functional-core` tip `7c731278` changes a quota-probe decision, launcher, test and documentation, not the Claude implementation. `src/adapters/claude-sdk.ts:58` creates the SDK query around owned input; `src/ahap-claude-runner.ts:39–76` accepts queue/steer and checks expected turn identity. Rust understands Claude as a protected AHAP owner, with special message recovery and interrupt handling. The generic config enum (`config.rs:38`) lacks Claude; the four-runner build loop excludes it. Define pure Claude turn/input/permission transitions in `domain/adapter.rs` or a Claude submodule; wire a scoped adapter into `bin/herder_native_stdio/{owner_launch,scoped_profile}.rs`. Pin and package only the SDK bridge needed by the official SDK, with Rust owning admission, receipts and restart reconciliation. If Rust-only also means zero Node processes, resolve that SDK runtime dependency before committing to the transport. Test fresh/resume, queue during active turn, expected-turn mismatch, stop, permission answers, setModel, supportedModels, duplicate key and post-restart readback. Use synthetic HOME and a test SDK stream; require an opted-in disposable consumer before claiming live support.

## Ranked cutover work

Each row is a first **1–2 hour session** with a measurable outcome. L-sized areas will need subsequent slices. The first three produce prerequisites for a useful shadow deployment.

|Order|Session goal|Acceptance check|
|---|---|---|
|1|Pin the Claude connector contract and fix the catalog test oracle. Capture sanitized handshake, advertised schemas and required legacy calls in an isolated fixture. Include sessions.inventory in catalog samples.|Filtered dispatch test green; a client using the captured protocol lists the expected actions, reads one fixture session and receives a denial for another owner.|
|2|Connect the existing HTTP router to one real scoped application and an injected test authority; map identity per connection.|Through HTTP, a valid scoped test principal runs discover and sessions; expired, wrong-audience and wrong-owner requests fail without state changes.|
|3|Rehearse migration and rollback on synthetic copies. Map one TS session, HumanStop and pending delivery into the Rust owner DB. Capture identity, keys, schema revision and receipts.|Restart, fetch the same native ID and receipt, retain the stop, show one native effect, then restore the old reader and compare readback.|
|4|Implement the Codex model discovery vertical first; add remaining adapters as separate sessions.|Two native pages appear once, timeout in a sibling preserves Codex results, cache refreshes at the injected 60-second boundary.|
|5|Package Claude SDK bridge and exercise owned stream under the Rust launcher.|Two messages in one exact fixture session, stop applies to that turn, restart proves both messages and no second submission.|
|6|Serve one dashboard vertical from Rust HTTP: inventory → session → send → receipt.|Existing browser opens the session, sends one fixture input, sees its answer and survives refresh with the same session selected.|
|7|Implement older pages, one adapter per session, then browser acceptance.|All four readers meet the snapshot tests above; two upward scrolls retain anchor and end at exhaustion.|
|8|Rehearse fleet routing between two isolated nodes and capture peer capability discovery.|Wrong-host target denied; replay same key after lost acknowledgment on destination; one effect and origin receipt readable after restart.|
|9|Cover autonomous work: first waits and HumanStop, then quota/effort/tier and unfinished launcher.|Clock-driven scheduler restarts without double wake; an exhausted route and stopped session remain unsent; selected tier verified by native reader.|
|10|Close operator workflow, one contract per session: human requests, notes, settings.|Bound human answer reaches requesting session once; TTL notes expire and respect authorship; stale settings revision rejected and rollback survives restart.|
|11|Finish the active harness inventory, one disposable native lifecycle per adapter/profile/platform.|Create or register, deliver, read, resume and stop the same native ID on the installed candidate. Record capability exceptions and approve retirement of unused adapters before cutover.|
|12|Rehearse release with static assets, auth config references, schema backups and a reversible traffic change in staging.|Verify immutable digests, active process, real test connector and UI after switch and after rollback; compare receipts and pending operations across both directions.|

**Cutover gates.** A working authenticated connector with caller isolation, preservation of sessions and pending effects, dashboard/API parity on workflows actually used, installed harness lifecycle, correct remote ownership, durable automation and a rehearsed rollback block retirement of the TS daemon. Route the shadow instance read-only until writer ownership is fenced. A live rollback after new writes requires a reverse-compatible journal or verified reconciliation; restoring an older backup alone loses those writes.

**Can follow a production traffic switch only with explicit scope evidence.** Optional CDP account export, archive maintenance, QA controls and cosmetic dashboard features can move later if the owner verifies no active consumer depends on them. They remain requirements for full feature parity. Project release operators and hidden fleet readers may depend on names that never appear in the normal 50-tool list. Do not retire them based on discovery counts.

## Functional boundaries and confidence

Pure examples include config parsing (`config.rs:1`), completion transitions (`domain/completion.rs:50`), action classification and deserialization (`mcp/catalog.rs:68`), and typed settings patches (`application/settings.rs:49`). Models have a testable port and value validation; an async reader and caller-owned cache sit alongside the pure data. Rust `owner_reads.rs:191–219` combines authorization lookup, native fetch, cursor policy and response rendering; `adapters/codex/recovery.rs:102` puts route/turn decisions beside native recovery I/O. `owner_native_opencode.rs:70–97` bridges async I/O into synchronous control. For each planned vertical, extract clock/boundary/eligibility decisions only when the new behavior needs them, then test the adapter with one bounded fixture. No refactor was performed.

**Targeted results.** With the owning crate manifest and `--locked -p`, herder `--lib application::models::tests` passed 5/5; codex-rollout-page `older_pages_use_the_same_byte_boundary_after_an_append` passed 1/1; herder `--lib discovery_and_dispatch_agree_on_all_action_branches` failed 0/1 at catalog.rs:649. For sessions the schema reports {"inventory","list"} and the expected case set contains only {"list"}. This is a concrete test-coverage mismatch, not evidence that inventory dispatch itself fails. TS catalog probe passed 1/1 selected. No tests or code were changed in the deliverable.

**Limits.** This audit did not observe a real Claude session using the HTTP connector, perform a successful provider call from the isolated owner, inject a production failure, inspect private messages, establish the exact policy-projected catalog for every deployment, migrate production records or switch traffic. The observed connected Rust service and the isolated worktree artifact are separate measurements. No percentage of switch readiness follows from them.

## Web API source index

Literal API paths referenced by TS web server modules. Dynamic-prefix dispatch can cover multiple resources. Each needs an HTTP contract review; the Rust launcher currently exposes only MCP. Size M per route family, L for fleet and automation.

- MISSING · `/api/composer/transcription` · `src/web/composer-transcription.ts:8`
- MISSING · `/api/fleet/` · `src/web/fleet-wiring.ts:151`
- MISSING · `/api/fleet/control` · `src/web/fleet-wiring.ts:167`
- MISSING · `/api/fleet/access` · `src/web/fleet-wiring.ts:171`
- MISSING · `/api/mcp-connection` · `src/web/mcp-connection-api.ts:15`
- MISSING · `/api/quota-lens` · `src/web/quota-lens.ts:306`
- MISSING · `/api/quota-lens/status` · `src/web/quota-lens.ts:309`
- MISSING · `/api/quota-lens/summary` · `src/web/quota-lens.ts:318`
- MISSING · `/api/quota-lens/keys` · `src/web/quota-lens.ts:319`
- MISSING · `/api/quota-lens/rows` · `src/web/quota-lens.ts:320`
- MISSING · `/api/quota-lens/codex` · `src/web/quota-lens.ts:323`
- MISSING · `/api/quota-lens/fastagent` · `src/web/quota-lens.ts:324`
- MISSING · `/api/quota-lens/timeline` · `src/web/quota-lens.ts:325`
- MISSING · `/api/quota-lens/forecast` · `src/web/quota-lens.ts:326`
- MISSING · `/api/automation/launch-policy` · `src/web/server.ts:1181`
- MISSING · `/api/resources/s21-lease` · `src/web/server.ts:1838`
- MISSING · `/api/codex-quota-guard` · `src/web/server.ts:1842`
- MISSING · `/api/quota-lens` · `src/web/server.ts:1860`
- MISSING · `/api/coordination/context` · `src/web/server.ts:1864`
- MISSING · `/api/coordination/inbox-ack` · `src/web/server.ts:1903`
- MISSING · `/api/coordination/activity` · `src/web/server.ts:1914`
- MISSING · `/api/autopilot/stop` · `src/web/server.ts:1980`
- MISSING · `/api/coordination/session-end` · `src/web/server.ts:1988`
- MISSING · `/api/coordination/lifecycle` · `src/web/server.ts:1999`
- MISSING · `/api/state-separation` · `src/web/server.ts:2052`
- MISSING · `/api/hooks` · `src/web/server.ts:2117`
- MISSING · `/api/hooks/prohibitions` · `src/web/server.ts:2123`
- MISSING · `/api/hooks/activity` · `src/web/server.ts:2198`
- MISSING · `/api/harness-runtime` · `src/web/server.ts:2219`
- MISSING · `/api/logs` · `src/web/server.ts:2254`
- MISSING · `/api/autopilot/policy` · `src/web/server.ts:2283`
- MISSING · `/api/automation/disarm` · `src/web/server.ts:2456`
- MISSING · `/api/session-images` · `src/web/server.ts:2624`
- MISSING · `/api/session-files` · `src/web/server.ts:2635`
- MISSING · `/api/session-autocompact` · `src/web/server.ts:2654`
- MISSING · `/api/automation/project-launch` · `src/web/server.ts:2664`
- MISSING · `/api/quota-recovery/waits` · `src/web/server.ts:2707`
- MISSING · `/api/native-model-route-proof` · `src/web/server.ts:2719`
- MISSING · `/api/model-launch-verdict` · `src/web/server.ts:2755`
- MISSING · `/api/human-stop/status` · `src/web/server.ts:2785`
- MISSING · `/api/human-stop/generated-prompt` · `src/web/server.ts:2793`
- MISSING · `/api/quota-recovery/operator-cohort/enroll` · `src/web/server.ts:2809`
- MISSING · `/api/session-autostart` · `src/web/server.ts:2889`
- MISSING · `/api/autopilot/overview` · `src/web/server.ts:2994`
- MISSING · `/api/autopilot/choices` · `src/web/server.ts:3006`
- MISSING · `/api/autopilot/choices/select` · `src/web/server.ts:3032`
- MISSING · `/api/models` · `src/web/server.ts:3085`
- MISSING · `/api/adapters` · `src/web/server.ts:3094`
- MISSING · `/api/adapters/events` · `src/web/server.ts:3098`
- MISSING · `/api/fs/dirs` · `src/web/server.ts:3387`
- MISSING · `/api/statistics/activity` · `src/web/server.ts:3414`
- MISSING · `/api/events/stream` · `src/web/server.ts:3424`
- MISSING · `/api/events` · `src/web/server.ts:3470`
- MISSING · `/api/jobs` · `src/web/server.ts:3500`
- MISSING · `/api/scheduled-tasks` · `src/web/server.ts:3529`
- MISSING · `/api/session-target` · `src/web/server.ts:3572`
- MISSING · `/api/sessions/active` · `src/web/server.ts:3588`
- MISSING · `/api/sessions/activity/goals` · `src/web/server.ts:3591`
- MISSING · `/api/sessions` · `src/web/server.ts:3607`
- MISSING · `/api/sessions/label` · `src/web/server.ts:3648`
- MISSING · `/api/health/remediation` · `src/web/server.ts:3729`
- MISSING · `/api/sessions/new-or-resume` · `src/web/server.ts:3854`
- MISSING · `/api/conversions` · `src/web/server.ts:4258`
- MISSING · `/api/conversions/hermes-export` · `src/web/server.ts:4287`
- MISSING · `/api/automation/launch-policy` · `src/web/settings-api.ts:284`
- MISSING · `/api/settings` · `src/web/settings-api.ts:617`
- MISSING · `/api/settings/` · `src/web/settings-api.ts:617`
- MISSING · `/api/settings/background-indexing` · `src/web/settings-api.ts:633`
- MISSING · `/api/settings/connections` · `src/web/settings-api.ts:645`
- MISSING · `/api/settings/connections/check` · `src/web/settings-api.ts:693`
- MISSING · `/api/settings/connections/revoke` · `src/web/settings-api.ts:710`
- MISSING · `/api/settings/automation/stop-current` · `src/web/settings-api.ts:721`
- MISSING · `/api/settings/automation/disarm` · `src/web/settings-api.ts:791`
- MISSING · `/api/settings/fleet-confirmation` · `src/web/settings-api.ts:801`
- MISSING · `/api/settings/common` · `src/web/settings-api.ts:824`
- MISSING · `/api/settings/common/sync` · `src/web/settings-api.ts:831`
- MISSING · `/api/settings/common/opt-in` · `src/web/settings-api.ts:837`
- MISSING · `/api/settings/common/restore` · `src/web/settings-api.ts:880`
- MISSING · `/api/settings/audit` · `src/web/settings-api.ts:917`
- MISSING · `/api/settings/rollback` · `src/web/settings-api.ts:1016`
