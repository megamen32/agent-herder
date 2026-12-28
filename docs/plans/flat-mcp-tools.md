# Flat MCP tools (one tool per verb)

Owner decision 07.12.2026: every herder MCP tool is flat. One tool per verb, with
its own precise input schema and description, e.g. `workflow_run` instead of
`workflow(action="run")`. Context cost is not a concern: clients load schemas on
demand (code mode, GPT Admin search/schema).

Why: an AI picks the right tool by name, the schema shows only the fields that
verb accepts (no 15-variant `oneOf`), `readOnlyHint` is exact per tool, errors
point at one tool, and search/schema return one small schema.

## Scope

- `crates/herder/src/mcp/catalog.rs`: the catalog, discovery and dispatch.
- `crates/herder/src/mcp/transport.rs` (stdio `tools()`), `crates/herder-http/src/lib.rs`
  (`list_tools`): both take name, description and annotations from the catalog.
- `crates/herder/src/bin/herder_native_stdio/owner_coordination.rs` and the
  coordination request types: real schemas for coordination tools.
- Text that names old forms: tool descriptions, error/hint strings, built-in
  workflow reference (`example.api`), `deploy/workflows/*.ts` comments,
  docs (`docs/coordinator-quickstart.md`, `docs/rust-claude-connector.md`,
  `docs/handoff-20261206/RUNBOOK-1.md`, AGENTS.md if it names tools).

Out of scope: the domain enums, adapters, workflow engine behaviour.

## Design

1. Keep the `catalog!` enums and `dispatch(legacy_name, args)` as the internal
   authority. Internal callers (`dispatch("workflow", ...)`, `dispatch("wait", ...)`,
   workflow sandbox `herder("sessions", ...)`, saved workflows) keep working.
2. Add one table `FLAT: &[Flat { name, tool, action: Option<&str>, description }]`.
   This is the only list of advertised tools.
3. `discovery()` returns only FLAT rows. Schema of a row = the legacy tool's
   schema (after `delivery_schema`/`export_schema`/`widen_integers`), reduced to
   the `oneOf` variant whose `action` is `const`/single `enum` = row.action, with
   `action` removed from `properties` and `required`, and `$defs`/`definitions`
   kept (prune unused ones). One pure function `variant_schema(schema, action)`.
   Description = row.description (one or two sentences, verb first; move the
   useful facts from today's long per-group texts in transport.rs into the
   matching rows). Annotation `readOnlyHint` = the action is in the macro's
   `read` list.
4. `dispatch(flat_name, args)`: look up the row; reject args that carry `action`
   (`invalid_arguments`, message names the tool); insert `action`; call the
   legacy path. Rows without action (job_*, coordination flat tools, deliver
   envelope) pass through.
5. Legacy multiplexed names are no longer listed and are accepted by
   `dispatch` only until a HARD DEADLINE (owner 07.12: no forgotten leftovers):
   `pub const LEGACY_TOOL_NAMES_REMOVE_AFTER: &str = "2027-01-07";` in catalog.rs,
   next to a single `LEGACY_TOOL_NAMES` list and one comment saying what to delete.
   - (24.12.2026: the unit test is replaced by `scripts/check_remove_after.py`, which
     checks the same date on pull requests only, so a release is never blocked.)
     A unit test `legacy_tool_names_are_removed_by_deadline` fails once the
     current UTC date is after that date (message: "delete LEGACY_TOOL_NAMES and
     their dispatch arm, see docs/plans/flat-mcp-tools.md"). It is not ignored,
     not cfg-gated, and must stay red until the aliases are deleted.
   - Every successful legacy-name call carries `deprecated: {use: "<flat name>",
     removed_after: "2027-01-07"}` in its result (structured field) and logs one
     warn line with the caller, so we see who still uses them.
   - All internal callers in this repo switch to flat names NOW
     (`dispatch("workflow", ...)`, `dispatch("wait", ...)`, `dispatch("discover", ...)`,
     herder-http jobs/panel/hooks/scheduled, workflows.rs `herder()`,
     scoped_stop, export_mesh, owner_multi, tests, deploy/workflows/*.ts), so the
     deadline removal touches only the alias list. The workflow sandbox
     `herder(tool, args)` accepts flat names; a legacy name there gets the same
     deprecation field.
   The duplicates `coordination_note`, `agent_herder_search`, `session_queue`,
   `session_queue_processing_get/resume` fall under the same deadline.
6. Coordination tools get real schemas (`#[derive(JsonSchema)]` on their request
   types or mirror structs) instead of `{"type":"object"}`.

## Names

| Flat tool | Legacy tool + action |
|---|---|
| discover_nodes, discover_instances, discover_models, discover_projects, discover_model_quotas | discover.* |
| session_list, session_inventory | sessions.list / inventory |
| session_status, session_watch_snapshot, session_resolve, session_archive, session_unarchive, session_recent, session_context, session_messages, session_attachment, session_register | session.* (same action) |
| session_set_workspace | session.workspace |
| session_queue_get, session_queue_resume | session.queue_get / queue_resume |
| session_create, session_create_named, session_create_cloud | create.create / named / cloud |
| deliver_message | deliver.session |
| deliver_reply | deliver.reply_to |
| deliver_receipt | deliver.receipt |
| deliver_envelope | deliver without action (target/sender/inputId/message) |
| session_resume, session_stop, session_export | resume / stop / export |
| search_sessions | search.search |
| search_transcripts | search.indexed (= agent_herder_search) |
| watch_list, watch_status, watch_pin, watch_unpin, watch_mark_reported | watch.* |
| automation_list, automation_get, automation_wait_status, automation_create, automation_update, automation_pause, automation_delete, automation_reconcile, automation_reconcile_process, automation_cancel_execution | automation.* |
| workflow_list, workflow_get, workflow_status, workflow_save, workflow_run, workflow_cancel, workflow_trigger (+ any action added on main by then, e.g. delete) | workflow.* |
| workflow_block_list, workflow_block_get, workflow_block_save | workflow_block.* |
| wait_register, wait_await | wait.* |
| resource_<action> for all 15 actions | resource.* |
| config_get, config_set | configure.get / set |
| session_set_settings | configure.set_session |
| permission_get, permission_respond | permission.* |
| account_list | accounts.list |
| human_request_create, human_request_get, human_request_resolve, human_request_resolve_interactive | human_request.* |
| job_list, job_get, job_cancel | unchanged |
| coordination_note_create/list/get/update/delete, coordination_ownership_read/claim/answer, message_reaction, human_messages, project_digest | unchanged names, real schemas |
| project_memory_read, project_memory_write | project_memory read / write |
| worker_list, worker_update, worker_resolve, worker_reopen (all WorkerRequest variants) | worker.* |
| project_integration_status, project_integration_inventory | project_integration.* |

If a semantic check shows a name is misleading (e.g. what `search.search`
really searches), pick a clearer verb-first name and note it in the PR.

## Tests (pure, in catalog.rs)

- Completeness: every (tool, action) in the macro read/mutate lists and every
  coordination action maps to exactly one FLAT row; no FLAT name repeats.
- Every flat schema: `type: object`, no `action` property, no `oneOf` at the top.
- Equivalence: for each row, `dispatch(flat, args)` == `dispatch(tool, args+action)`
  on a sample input; `dispatch(flat, args with action)` is rejected.
- `discovery()` contains no legacy multiplexed name; legacy names still dispatch
  and carry the `deprecated` field; the deadline test above.
- No call site in the repo (outside the alias table and its tests) uses a legacy name: a test greps `crates/` and `deploy/` sources.
- `readOnlyHint` matches `Access::Read`.
- Update `herder-http/tests/initialize_http.rs` and `crates/herder/tests/launcher_scoped_profile.rs`
  expectations instead of weakening them.

## Callers outside the repo (lead does these after merge)

- Skill codex-briefing-v2: `create`/`deliver`/`session_await` -> `session_create`,
  `deliver_message`, `wait_await`.
- Saved workflows on server-100 that call `herder("sessions", ...)` etc.: rewrite to
  flat names before 2027-01-07 (the lead lists them with workflow_list/get after deploy).
- GPT Admin hub: no herder-specific tool names (checked go-hub); nothing to change.

## Part B: one adapter never takes down the core (incident 07.12 19:52 MSK)

herder-http on server-100 crash-looped: `AHAP zcode startup failed: Initialization
{ phase: "init", cause: Remote }`. In `crates/herder/src/bin/herder_native_stdio/owner_opencode.rs`
(`AhapClient::open_bounded_startup` map_err) only `OutcomeUnknown | BeforeSend | Unavailable`
causes become `owner_unavailable::AdapterStartupUnavailable`; every other cause is a
fatal startup error for the whole process.

Fix: ANY adapter startup/initialization failure (all `AhapError::Initialization` causes,
and other owner start errors of one instance) degrades only that instance to
unavailable. The core starts; that instance's calls answer a structured
`adapter_unavailable` with the original cause text (so `discover_instances` /
`session_status` show why), and the log has one line with harness, instance and cause.
Check `owner_multi.rs` and the other owner start paths for the same pattern.
Test: a unit/integration test where one owner fails init with `Remote` and the other
owners still serve requests. Accept with `cargo check --bins` plus the dev-instance
live check of AGENTS.md (a profile whose zcode runner fails init; core must answer).
