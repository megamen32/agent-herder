# Session links: renderer inventory

The owner-visible identity is the native `harness/session_id`. Keep titles as
separate context. Consume `SessionLink` from the backend rather than assembling
an address or caption in the browser or a notification client.

| Surface | Presentation |
| --- | --- |
| Costs | `quota-panel.tsx`, job root and its parent/child branches |
| Plan, items, activity, waits map | `mcp/transport/{progress,waits}.html`, shared by the site and MCP progress window |
| Unfinished | `session-metadata.tsx`, from `/api/unfinished` |
| Session lists | `session-sidebar.tsx`, including the welcome list and previews |
| Additional web references | Workflow steps and children, search results, permissions, stop and hook settings, and notice/question cards |
| Telegram | Private topic chooser, group connection menu and receipt, owner notices (including old bookmarks) |
| Phone | Owner-notice push payload (no test sends) |

Existing inbound bookmarks are not display formats. Keep parsing them so older
messages and bookmarks still open. Keep machine identifiers in API and data
attributes; they are not labels. Raw diagnostic records are not rewritten.

For a goal assignee bound to an opaque reference, the HTTP MCP handler reads
its authorized \`session_context\` once per distinct reference and projects
the result into the same \`assigneeLink\` field. The plan, items, waits map,
and embedded progress window consume that field; if the address cannot be
read they show the member name, not a guessed session or an opaque reference.


The activity panel uses the same lookup for the goal's recorded session. The
callback waits map takes links from already authorized registered endpoints;
a missing title does not prevent an exact link and an unresolved endpoint
does not get a guessed link. None of these reads sends a callback.
