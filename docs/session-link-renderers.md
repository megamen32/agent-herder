# Session links: renderer inventory

The owner-visible identity is the native `harness/session_id`. Keep titles as
separate context. Consume `SessionLink` from the backend rather than assembling
an address or caption in the browser or a notification client.

| Surface | Presentation |
| --- | --- |
| Costs | `quota-panel.tsx`, job root and its parent/child branches |
| Plan, items, waits map | `mcp/transport/{progress,waits}.html`, shared by the site and MCP progress window |
| Unfinished | `session-metadata.tsx`, from `/api/unfinished` |
| Session lists | `session-sidebar.tsx`, including the welcome list and previews |
| Additional web references | Workflow steps and children, search results, permissions, stop settings, and notice/question cards |
| Telegram | Session mirror and owner-notice rendering |
| Phone | Owner-notice push payload (no test sends) |

Existing inbound bookmarks are not display formats. Keep parsing them so older
messages and bookmarks still open. Keep machine identifiers in API and data
attributes; they are not labels.
