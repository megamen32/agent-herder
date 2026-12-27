# Real answers of the ChatGPT runner (recorded 22.12.2026)

Each file is `{tool, args, result}`: the structured result of one herder MCP call as the runner → AHAP → herder-http
path returned it for our own test chats. Only the node name is renamed (`node-1`); the field shape and the links between
ids are untouched. Nothing in them is an account id, an e-mail or a token.

| case | files |
| --- | --- |
| a role chat with no tab of ours (the autopilot's summarizer) | `role_chat_no_tab.*` |
| a working chat that has a tab (`/autopilot` start, then the reply) | `work_chat.*` |
| the leader's verdict, which the conversation data wraps in `<escape>…</escape>` | `leader_escape.*`, `leader_escape_special.session_messages.json` (`<`, `&&`, `>` and JSON escapes inside) |
| the autopilot's record of a chat whose correction was handed out once and never sent (production, 23.12.2026) | `pending_correction.chat_record.json` |
| one turn on Medium as the page's data holds it, with comments before the final answer (28.12.2026; structure recorded, ids and texts replaced) | `level_turn.conversation.json` |
| a delivery into our own test chat (refused: `chatgpt_draft_present`) | `test_chat.deliver_*` |

`session_status` of a chat with no tab answers `status: unknown` with `cacheMiss: no_mounted_tab`; the reply rows carry
no `endTurn`/`completionStatus` (the evidence is private, see `ended_message_ids`).
