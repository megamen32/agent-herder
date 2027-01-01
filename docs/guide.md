# Herder in three pages

Herder (BezHarness, repo `agent-herder`) sees the chats of every AI agent on your machines and drives them from one place. People use the **web panel** `https://agent.bezrabotnyi.com`; agents use **MCP** at `/mcp` (63 tools, the limit of the catalogue test). Both go through the same Rust core. Russian: [guide.ru.md](guide.ru.md). Every tool by group: [overview](overview.md).

Marks: **✔** tried read-only on 29.12.2026 on the running release and it answered · **◇** in the code and the tool list, not tried because it writes · **✖** does not work or has a known limit. A test checks that every tool named here is in the catalogue.

## See what is running

- **Which machines and agents are connected, which models, how much limit is left.** `discover_instances` ✔ (`kind: "nodes"` for machines, `kind: "projects"` for projects), `discover_models` ✔, `discover_model_quotas` ✔, `account_list` ✔. Panel: **Машины**, **Лимиты**. Connected on 29.12: Codex, Claude Code, claude.ai, two ChatGPT accounts, DeepSeek, ZCode, OpenCode on server-100, two OpenCode on server-88. ✖ The projects of Codex answer “not connected”.
- **What needs my attention.** `watch_status` ✔ (stalled chats, quotas). Panel: **Дела** (what agents do and what is stuck), **Вопросы** (what waits for you).
- **List chats and their state.** `session_list` ✔ (✖ one page for Codex is 88 K chars; ask for fewer), `session_inventory`, `session_status` ◇. Panel: **Чаты**.
- **Read a chat.** Messages `session_messages` ◇ (`last_assistant: true` for the last answer), a file from it `session_attachment` ◇, export `session_export` ◇ (also a claude.ai project).
- **Find something said in any chat, or who did what between two hours.** `search_transcripts` ◇ (`session_ref: …` for one chat, `from: …`/`to: …` for a window), by title `search_sessions` ◇. Panel: **Поиск**.
- **Cost of today's or this week's items.** `session_list` with `cost_days: 7` ◇. Panel: **Лимиты**, **Статистика**.
- **What happens inside herder.** Panel: **Журнал**. Which MCP servers and skills an agent has: `extension_list` ✔ (needs `instance_ref: …`).

## Start and steer an agent

- **Start a new chat with a task**, here or in the cloud. `session_create`, `session_create_cloud` ◇. Panel: **Новый**.
- **Write into a chat exactly once.** `deliver_message` ◇: the same `request_key: …` never sends twice; what happened is in `deliver_receipt` ◇.
- **Stop it, continue it, put it away.** `session_stop`, `session_resume`, `session_archive` ◇ (`archived: false` brings it back). A stop from a person holds: automation does not undo it.
- **Change its model or settings for the next turn, or its folder.** `session_set_settings`, `session_set_workspace` ◇; a chat herder did not start must first be registered: `session_register` ◇. Which chat am I: `session_context` (✖ only after registering), `session_resolve` ◇.
- **Give an agent MCP servers or skills.** `extension_set` ◇.
- **Keep going after an error, a limit or a restart.** Nothing to call: herder continues an interrupted turn itself ◇ ([recovery](system/recovery.md)). `/autopilot` and `/goal` in a chat make it go on toward a goal after each turn ◇ ([autopilot](autopilot.md)).

## Hand out work

- **Split big work into shared items and let herder give them out.** `goal_set` ◇ with `id: …` and `text: …`; `after: […]` (what must close first), `size: "S" | "M" | "L"` (who gets it), `gain: "owner" | "upkeep" | "tidy"`. The `hand-out` workflow starts free items every minute on the first model with limit left in that size's list and closes them from the worker's answer.
- **See who works on what.** `goal_list` ✔: without a topic a short view of every topic, with `topic: …` its items. Panel: **Дела**; which models get which size: **Проекты**.
- **A plan above the items** (goal, directions, items, any depth, with a lead and a measure): described in [the goal tree](goal-tree.md).
- **Lessons for the next workers of a project.** `project_memory_write` with `kind: "lesson"`, read with `project_memory_read` ◇.
- **Show progress inside the chat.** `progress_show` ✔.

## Ask another agent

- **Write to agents by topic and read the answers.** `mailbox_post`, `mailbox_read` ◇ (the most used tools), see topics `mailbox_list` ✔, join one `mailbox_join` ◇.
- **Bring in an agent without herder MCP.** A link: `mailbox_share` ◇ with `topic: …` to a topic, without it to start one.

## Wait for something

- **Sleep and wake up later**: at a time, when another chat ends, when a workflow run or a process ends. `wait_register` ◇ (ends your turn), `wait_await` ◇ (waits now, in the background for clients that support tasks).

## Take a shared thing (a phone, a browser, a restart)

- **Take** `resource_acquire` ◇ (with `ttl: …` and a reason; asking again prolongs), **release** `resource_lease_release` ◇, **see who holds what and who waits** `resource_status` ✔.

## Automate with workflows (saved TypeScript scenarios)

- **See, read, save, delete.** `workflow_list` ✔, `workflow_get` ✔ (`name: "example.api"` is the built-in API reference; `show: "revisions"` its versions), `workflow_save`, `workflow_delete` ◇. Reusable blocks: the same tools with `kind: "block"`. Panel: **Процессы**, **Расписание**.
- **Run and follow.** `workflow_run`, `workflow_runs`, `workflow_status`, `workflow_cancel`, `workflow_resume` (`answer: …` answers its question), `workflow_artifact` ◇. Background jobs: `workflow_runs` with `jobs: true` (20 short rows), `workflow_status` and `workflow_cancel` with `job_id: …`.
- **Switch a schedule off, keep state.** `workflow_get` with `show: "automations"`, `workflow_automation_update` (`enabled: false`), `workflow_state_list`, `workflow_state_set` (`delete: true` removes) ◇.
- **Running now** (✔ `workflow_list`, with triggers): `hand-out` (gives out items), `ci-repair` (fixes red main branches), `merge-green` (merges the owner's green PRs), `daily-check`, `nightly-live-path`, `limit-handover`, `roadmap-check`, `np-repair` (takes repair jobs from Notice Place, one session per incident in the project's folder; settings in its state `config`), `worktree-sweep`, `dots-hourly`, `dots-lead`, `autopilot-discovery`, `bezbrowser-chat`; on request `focus-group` (cheap models try a site) and `account-move` (moves the sign-in of an account to another profile: [account-move](account-move.md)).

## Ask a person

- **Ask the owner and get the answer back into the same chat.** `human_request_create`, `human_request_get`, `human_request_resolve`, `human_request_resolve_interactive` ◇. Panel: **Вопросы** (with push).
- **Answer an agent's permission prompt.** `permission_get`, `permission_respond` ◇.

## Change settings

- **One setting by scope and revision.** `config_get` ◇ (✖ needs `target: …` or `key: …`), `config_set` ◇. Panel: **Настройки** (link «Что умеет пастух» opens the Russian guide), **Проекты** (models per item size, GPT account, where to run).
- **Separate programs** ◇: `loadwatch` (who loads the machine), `leakwatch` (keys in pushes), `herder-rollout` (install green main, roll back).

## Old names

Old names leave the list but still answer until their date, with `deprecated: {use, removed_after}`; an error answer names the replacement too.

- Joined into a neighbour until 2027-04-05: `discover_nodes`, `discover_projects`, `session_last_assistant`, `session_unarchive`, `workflow_block_list`, `workflow_block_get`, `workflow_block_save`, `workflow_revisions`, `workflow_automations`, `workflow_state_delete`, `workflow_answer`, `mailbox_invite`, `job_list`, `job_get`, `job_cancel` (the switches above).
- Retired until 2027-04-05: `watch_list`, `watch_pin`, `watch_unpin`, `watch_mark_reported` → `watch_status`; `automation_create`, `automation_update`, `automation_pause`, `automation_cancel_execution` → `wait_register` for one wake, `workflow_save` with triggers or `workflow_automation_update` for a repeating one.
- Retired until March 2027: `session_recent` → `session_messages`, `session_search` → `search_transcripts`, `resource_list` → `resource_status`, `resource_declare`, `resource_heartbeat` → `resource_acquire`, `resource_cancel` → `resource_lease_release`.
- Retired and “not connected”: `coordination_note_create` and the rest of the old coordination notes, `worker_list`, `project_integration_status`, `human_messages`, `project_digest_queue`. Use mail and shared items instead.

## Where to read more

- [overview](overview.md): every tool by group, the plan fields of shared items, how old things are removed.
- [goal tree](goal-tree.md): the plan above shared items.
- `docs/system/`: design notes per subsystem (problem, ideal, plan); they are for changing herder, not for using it.
