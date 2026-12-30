# Cover a coordinator during a Claude Web limit

Save [the recipe](../crates/herder/workflows/limit-handover.ts) with `workflow_save`
on a workflow owner that can reach the registered Claude Web channel and the
deputy instance in the same Herder process. Use one saved copy per channel.
The recipe runs every minute. It stays off until `workflow_state_set` sets the
saved workflow's `config` key. Example value (replace the placeholders):

```json
{
  "enabled": false,
  "channel": "claude-web:chan_REPLACE",
  "route": [{"instance_ref": "worker-instance", "model": "worker-model"}],
  "folder": "/path/to/checkout",
  "project": "project-topic",
  "brief": "Follow project rules. Finish open tasks. Do not release or change access."
}
```

Set `enabled` to true to start. Set it to false to pause ticks, including
pending returns. This does not cancel an already admitted ask. Resume with the
same channel and project to finish the return. Drain any old manual runs before
replacing a saved definition. No relay target or credentials are required.

`session_status` with `include_limit: true` returns `limit` with `status`,
`window`, `resets_at_ms` and `seen_at`. A channel follows its current session.
Only a rejected event with a future reset and at least ten minutes left starts
work. Missing evidence leaves the next tick to check again. The brief includes
open project goals and unread important mail for the coordinator, when available.

`workflow_state_list` shows `handover:<channel>:<reset-ms>`. The revision check
claims `asking` before dispatch. The writer's `workflow_status` supplies the
child reference. `answered` holds the report. The same deputy continues while
more than ten minutes remain. A blank or unchanged answer pauses work for five
minutes and preserves the last report. A final line of `NO_WORK_LEFT` stops
continuations until handback. A clear reading hands back early. With no answer
at reset, the recipe waits fifteen more minutes and then
names the silent session if known.

The recipe asks with `onlyUnsent: true`. A route can advance only when the
engine proves no child was created and no message sent, or the existing
session refused a continuation before delivery. A transient refusal (including
502 with explicit no effect) can fall through with zero retries; a permanent
refusal stops the route. An ambiguous outcome keeps `asking` claimed.
After a proven refusal, `pending` retries the same reset after 1, 2, 5, then
10 minutes per attempt while at least ten minutes remain. Clearance or expiry
closes an unstarted handover without a report. A refused continuation restores
`answered`, its report and round count, with the same backoff.

A reset handed back early (the limit read clear before it) can be used up again.
A rejection newer than that clearance starts a new takeover in the same row:
`take` counts it and `endedAt` holds the clearance. It asks a new deputy with a
fresh brief, and has its own delivery key and seat. An older rejection starts
nothing. `unknown` and `returning` rows stay frozen.

While the deputy works it holds the role `deputy` of the project topic, taken by
the first tick that knows its session and given back with the report. Herder
gives it the letters that reach a member of that topic whose limit is used up
([coordination](system/coordination.md)).

`returning` claims the channel send. The delivery key is scoped to the owner,
instance and saved workflow. Only an explicit no-effect refusal enters `retry`;
the next tick resolves the channel again. `unknown` and interrupted `returning`
records require checking the run and recipient history before taking action.
`done` records a successful channel return and posts no letter, so the
coordinator wakes once. Only an `unknown` send also posts the report to the
mailbox; if that fails it logs a warning and never reopens delivery. Keep the records while their reset can recur. They
contain project context and reports; use the same access controls as the project.

## A limit of your own

To keep a reserve, or to try the handover without waiting for the provider, set
a lower limit in the runtime settings document (`harness-runtime-settings.json`,
read again on every use, no restart):

```json
{ "ownLimits": { "claude": { "session": 90, "weekly": 95, "until": "2026-12-29T18:00:00+03:00" } } }
```

`session` is the five-hour window; a window left out keeps 100. `until` is
required: after it, or without it, nothing is held back, and it is the reported
reset when it comes before the window's own. When the last reading
of a window is at the limit, `session_status` reports `limited` (with
`"own": true`) for claude.ai sessions, so this recipe and the relay of letters
act as at a real refusal, and a new turn on a Claude Code worker ends with the
same quota failure, so a workflow goes on to its next model. Running turns
finish. Raise the number, or remove the entry, and Claude is used again. Herder
cannot stop claude.ai itself: chats there go on answering.

Invalid percentages or dates are ignored and recorded once in Herder's journal with their field and value.
