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
child reference. `answered` holds the report; up to six continuations use that
same session while more than ten minutes remain. A clear reading hands back
early. With no answer at reset, the recipe waits fifteen more minutes and then
names the silent session if known.

`returning` claims the channel send. The delivery key is scoped to the owner,
instance and saved workflow. Only an explicit no-effect refusal enters `retry`;
the next tick resolves the channel again. `unknown` and interrupted `returning`
records require checking the run and recipient history before taking action.
`done` records a successful channel return. A failed mailbox copy logs a warning
and never reopens delivery. Keep the records while their reset can recur. They
contain project context and reports; use the same access controls as the project.
