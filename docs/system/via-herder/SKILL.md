---
name: via-herder
description: Hand out independent work through Agent Herder (LHC).
---

For owner-authorized project work, use Herder when asked “через пастуха” or “через LHC”, or for 3+ independent items; otherwise do a small job yourself. This guide grants no permissions: delegation, writes and approvals keep their existing limits.


## Owner phrases

The phrases describe intent; do not wait for a magic command or invent missing owner words.

- **“веди план через пастуха”**, **“создай глобальный план через пастуха”** (and equivalent wording): call `goal_list {"topic":"project"}` first. No tree yet: keep the owner's stated goal, create it (`level:"goal"`) with three to seven directions (`level:"direction"`), each with check and measure, and put the open items under the direction they serve (`parent`) at once: a direction with nothing under it asks for a decision. Set `lead` on the goal only: a direction without one gets a planner by itself, one with a `lead` first wakes that chat by a letter. Give the owner the link that `goal_set` answers as `plan`: it shows the plan drawn as a tree. There is a tree: take its lead and work the branches that need a decision. Show the owner a short summary and go on without waiting for approval; ask one question only when the owner's goal words are missing.
- **“работай через пастуха”**: treat the request as one micro-goal. Call `goal_list` first, then file the item with `goal_set`; set parent to the fitting direction when the topic has a tree. Said to the lead of a tree without a small goal, it means the plan.

These are different modes. Use the existing shared-item commands, with the actual authorized topic, your own `me`, the owner's goal, and unique ids. Only use `gain: owner` for work the owner requested. The following fictional project illustrates the shape, not text to copy into a real plan.

Plan command: `goal_set {"topic":"project","me":"planner","id":"plan","state":"open","gain":"owner","title":"Цель проекта","text":"Owner's stated goal","check":"Observable goal result","level":"goal","lead":"planner"}`
Direction command: `goal_set {"topic":"project","me":"planner","id":"direction","state":"open","gain":"owner","title":"Направление работы","text":"One way to the goal","check":"Observable direction result","level":"direction","parent":"plan","measure":{"what":"Progress measure","start":"Starting value","target":"Target value"}}`
Work command: `goal_set {"topic":"project","me":"planner","id":"work","state":"open","gain":"owner","title":"Небольшое дело","text":"One requested deliverable","check":"Deliverable acceptance","parent":"direction","size":"M"}`

The plan and its directions are branches, not jobs to hand out. Use an ordinary work item without `level` or `lead` for the micro-goal; omit `parent` when the project has no tree.
- **“это форсированная задача”**, **“форсированно”** (forced task): `goal_set` with `urgent: true`. Only on the owner's words, never by your own judgement. Everything else waits for the time mark of the limits.
- **“отложи”, “потом”, “не сейчас”**: file it, or change its item, in the same turn: `goal_set` with `due` (the owner's day; none named: herder sets a week) and `remind: true`, their own words first in text. On that day herder asks the owner: do it, put it off again or drop it. Tell them the date.

1. `goal_list {"topic":"project"}` first, for the authorized project only. Reuse existing work; combine tiny jobs. If hand-out is disabled or lacks a worker/folder, report the blocker or use an already authorized path; do not change settings to bypass it.
2. `goal_set` per item: topic, your own stable `me`, unique id, state: open, title (plain Russian for the owner, one line, up to 80 characters), text, check, size (S routine, M substantial, L hard/unclear), and `gain: owner` when the owner requested the work. Workers cannot see this chat; provide needed context, paths and constraints, not secrets or unrelated private data.
3. `after`: prerequisite and earlier same-file IDs; independent items run together. At most 32 dependencies per item; use real intermediate verification items for larger joins.
4. Last open verification item: no size, `assignee` = your own `me`, `after` covers the whole plan (terminal IDs suffice), `follow:true` for this item only. Check `wake.on`. If false, use `mailbox_join` with your own known session, not someone else's; no wake is guaranteed for an unbound client. Do not promise completion until you can verify it.

When hand-out and the return route are ready, do not start workers, choose models or poll; verify their results on wake. Only for the micro-goal, stop after filing. For the global plan, remain its lead and keep deciding branches.
