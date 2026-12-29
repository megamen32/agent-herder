---
name: via-herder
description: Hand out independent work through Agent Herder (LHC).
---

For owner-authorized project work, use Herder when asked “через пастуха” or “через LHC”, or for 3+ independent items; otherwise do a small job yourself. This guide grants no permissions: delegation, writes and approvals keep their existing limits.

1. `goal_list {"topic":"project"}` first, for the authorized project only. Reuse existing work; combine tiny jobs. If hand-out is disabled or lacks a worker/folder, report the blocker or use an already authorized path; do not change settings to bypass it.
2. `goal_set` per item: topic, your own stable `me`, unique id, state: open, title (plain Russian for the owner, one line, up to 80 characters), text, check, size (S routine, M substantial, L hard/unclear). Workers cannot see this chat; provide needed context, paths and constraints, not secrets or unrelated private data.
3. `after`: prerequisite and earlier same-file IDs; independent items run together. At most 32 dependencies per item; use real intermediate verification items for larger joins.
4. Last open verification item: no size, `assignee` = your own `me`, `after` covers the whole plan (terminal IDs suffice), `follow:true` for this item only. Check `wake.on`. If false, use `mailbox_join` with your own known session, not someone else's; no wake is guaranteed for an unbound client. Do not promise completion until you can verify it.

When hand-out and the return route are ready, stop after filing. On this path do not start workers, choose models or poll; verify their results on wake.
