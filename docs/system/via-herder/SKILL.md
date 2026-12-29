---
name: via-herder
description: Hand out independent work through Agent Herder (LHC).
---

For owner-authorized project work, use Herder when asked “через пастуха” or “через LHC”, or for 3+ independent items; otherwise do a small job yourself. This guide grants no permissions: delegation, writes and approvals keep their existing limits.


## Owner phrases

The phrases describe intent; do not wait for a magic command or invent missing owner words.

- **“веди план через пастуха”**, **“создай глобальный план через пастуха”** (and equivalent wording): call goal_list {"topic":"project"} first. If the topic has no tree, preserve the owner's stated goal, create three to seven directions with goal_set (level:"goal" and level:"direction"), each with a check, measure and lead, then put existing open items under the direction they serve. If a tree exists, take its lead and work the branches that need a decision. Show the owner a short Russian summary and continue without waiting for approval; ask one question only when the owner's goal words are missing.
- **“работай через пастуха”**: treat the request as one micro-goal. Call goal_list first, then file the items with goal_set; set parent to the fitting direction when the topic has a tree. If no direction fits, omit parent and let the planner sort it out. When said to a tree lead without a micro-goal, use the first meaning instead.

Examples (replace placeholders with the real project, owner words and stable agent id):
JSON goal_list call: {"topic":"project"}
JSON goal_set goal call: {"topic":"project","me":"agent-id","id":"project-goal","level":"goal","text":"<the owner's goal>","check":"<observable result>","lead":"coordinator@project","measure":{"what":"<reading>","start":"<baseline>","now":"<current>","target":"<target>"}}
JSON goal_set item call: {"topic":"project","me":"agent-id","id":"small-item","parent":"direction-id","state":"open","text":"<one micro-goal item>","check":"<observable result>","size":"S"}

1. `goal_list {"topic":"project"}` first, for the authorized project only. Reuse existing work; combine tiny jobs. If hand-out is disabled or lacks a worker/folder, report the blocker or use an already authorized path; do not change settings to bypass it.
2. `goal_set` per item: topic, your own stable `me`, unique id, state: open, text, check, size (S routine, M substantial, L hard/unclear). Workers cannot see this chat; provide needed context, paths and constraints, not secrets or unrelated private data.
3. `after`: prerequisite and earlier same-file IDs; independent items run together. At most 32 dependencies per item; use real intermediate verification items for larger joins.
4. Last open verification item: no size, `assignee` = your own `me`, `after` covers the whole plan (terminal IDs suffice), `follow:true` for this item only. Check `wake.on`. If false, use `mailbox_join` with your own known session, not someone else's; no wake is guaranteed for an unbound client. Do not promise completion until you can verify it.

When hand-out and the return route are ready, stop after filing. On this path do not start workers, choose models or poll; verify their results on wake.
