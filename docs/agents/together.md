# Working beside other agents

## Shared resources

Before you restart herder or the bezbrowser bridge, run something on a Chrome profile or work with a phone, call `resource_acquire`:

- `resource_ref`: `herder-restart`, `bezbrowser-restart`, `chrome-maha`, `chrome-pro100`; `resource_status` without arguments shows the rest;
- `holder`: your id in the mailbox;
- `ttl`: seconds;
- `info.purpose`: why;
- `until`: what you wait for: `session:…`, `run:…` or `item:topic/item`.

Don't write a ban in words ("don't restart until I confirm"): take the resource with `until`, and herder lifts it by itself even if you are asleep. The note in the topic `agents` is written by itself and wakes nobody. Need it longer: call `resource_acquire` again. Finished or no longer waiting: `resource_lease_release`.

This is a warning, not a ban. If the resource is taken, the answer says by whom, until when and why; whether to wait or go on is your decision. In the queue: switch to other work you have, herder writes to your session when your turn comes. Don't poll. End the turn and wait only if no other work is left.

Code that checks whether a resource is taken must never block: a taken, expired or unreachable resource stops neither a rollout nor a restart. More: [resource-lease-queue](../resource-lease-queue.md).

## Letters

Work in parallel and send as few letters as possible. There is no numerical limit: one letter with the whole context costs less than waking someone twice. What can be undone you do at once and silently: roll out what is ready yourself with `herder-rollout apply`, without waiting for someone else's rollout or agreeing it. Write only if something others use is broken (`important`) or your work stands still without the answer (`question`), and put the whole context into that one letter. Only the owner can forbid something or order waiting. Ask them before deleting data, spending, changing keys or stopping a shared service.

## Waiting for other work

Don't poll and don't ask to be written to: call `goal_set` with `follow: true` on the item of that work (no item: a new one with `id`, `text` and `assignee`). Finished work that others follow: close the item once, herder wakes everybody itself. More: the event section («Событие») in [coordination](../system/coordination.md).
