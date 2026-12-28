---
name: via-herder
description: Hand out independent work through Agent Herder (LHC).
---

Use Herder when asked “сделай через пастуха” or “через LHC”, or when there are at least three independent items. Do a single 15-minute job yourself.

1. Call `goal_list {"topic":"project"}` first. Use the project topic throughout. Reuse existing work and combine tiny jobs to save worker startup time.
2. Call `goal_set` once per item. Give it a unique `id`, `state: "open"`, and a `text` with the full context, paths, constraints and expected result. The worker cannot see this chat. Specify an observable `check` and `size`: S for routine work, M for substantial work with clear steps, L for hard or unclear work.
3. Set `after` to the IDs of prerequisites and earlier items touching the same files. Leave independent items free to run together.
4. Add one last open item with its own ID, text and check. Omit `size`, set `assignee` to your own participant ID (the author), and put every other item ID in `after`. Herder wakes you once with their results so you can verify and report.

Stop after filing. Never start workers, choose models or poll.
