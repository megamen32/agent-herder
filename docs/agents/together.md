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

## Coordination decision checks

Use these as observable acceptance cases, not as claims that the policy has been exercised in production:

| Situation | Required agent action | Observable result |
| --- | --- | --- |
| A change is reversible (for example, a ready rollout or restart), and no owner prohibition applies | Do it promptly and silently; do not wait for another agent's approval or rollout. Resource leases are advisory and never a blocker. | The agent performs its own ready action; no coordination letter is sent merely to announce it. |
| An action is irreversible or consequential (deleting data, spending, changing keys, or stopping a shared service) | Do not perform it until the owner gives specific consent. A reversible substitute may proceed if it does not cross the boundary. | The irreversible effect does not occur without consent; any request includes the specific action and context. |
| The owner explicitly forbids an action or orders waiting | Honor that owner instruction. This is the exception to the default of acting without peer approval; another agent cannot issue the prohibition. | The forbidden action is not performed while the owner's instruction applies; ordinary unrelated work continues. |

A letter is warranted only when something others use is broken (`important`) or progress is blocked on an answer (`question`), and should carry the full context. Peer preference, a held advisory lease, or a desire to coordinate is not itself a reason to wait or write.

## Waiting for other work

Don't poll and don't ask to be written to: call `goal_set` with `follow: true` on the item of that work (no item: a new one with `id`, `text` and `assignee`). Finished work that others follow: close the item once, herder wakes everybody itself. More: the event section («Событие») in [coordination](../system/coordination.md).
