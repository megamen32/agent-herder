# Return a quota-limited parent's work via a child

Like [cadence](cadence-scheduler.md), this is an opt-in saved recipe. Save
[limit-handoff.json](../crates/herder/workflows/limit-handoff.json) with
`workflow_save` on the authorised owner. Configure its `workflow_state_set`
with `name: "limit-handoff"`, `key: "route"` and a value containing `target`
(the owner's configured Herder MCP relay target) and `instance_ref` (the exact
OpenCode instance from discovery). Both must point to the same owner. The
workflow host needs its GPTAdmin relay; the target needs create, status and
human-request access. Set `route.escalation_ref` to an authorised operator
session on that owner for queued-create timeouts. Otherwise the workflow tries
the original parent, which may be outside the owner's grants.
`AGENT_HERDER_LIMIT_HANDOFF_MODEL` on the workflow host
overrides `opencodex/gpt-6.1-terra` for new runs.

Route fields (owner state, `name: "limit-handoff"`, `key: "route"`):

- `target`: the owner's Herder MCP relay target (required).
- `instance_ref`: the exact instance from discovery (required). A ChatGPT instance goes here.
- `escalation_ref`: an authorised operator session for queued-create timeouts (optional).
- `model`: the create model (optional).
  - Absent: the workflow default applies (`AGENT_HERDER_LIMIT_HANDOFF_MODEL`, else `opencodex/gpt-6.1-terra`).
  - A non-blank string: that model is sent, replacing the default.
  - An empty or blank string, or `null`: no model is sent, and the adapter chooses its own default.

The route is applied when the recipe runs, so it is not part of the saved event input.
Replays of a saved run read the same route state from the journal.

The event producer uses the existing authorised `workflow_run` mutation, not
the public `/hooks/` listener. Pass the **original** brief, a unique immutable
event ID, the exact Claude parent peer and an absolute UTC reset in milliseconds.
`event_id` must be 1–160 ASCII letters, digits, hyphens, underscores or dots.
Spaces and colons are invalid (use `evt-123`).

```json
{
  "name": "limit-handoff",
  "args": {
    "event": "rate_limited",
    "event_id": "evt-123",
    "parent": {"hostId":"claude-web","harness":"claude","nativeSessionId":"session_example"},
    "brief": "Complete the original task.",
    "reset_at_ms": 1800000000000
  }
}
```

`exhausted` is also accepted. If the producer cannot determine the reset,
omit it: the workflow warns, permits ordinary readiness delivery and measures
the escalation window from child admission. Reuse the same event ID and payload on replay.
The route is owner state; event data cannot select a relay, instance or model (`model` included).
The create key carries the reset into durable callback enrollment. While queued,
the workflow checks the same create with the same key every thirty seconds.
A relay deadline (`gptadmin_deadline`, or `owner_read_timeout`) does not fail the run: the create may
already be admitted, so the workflow logs a warning and retries the same keyed create until the create
deadline. Unsettled retries back off: 30s, 60s, 120s, 240s, then 300s, each wait clipped to the deadline
(`create_retry_delay` in `decide.rs`). The backoff counts consecutive
unsettled replies; a queued reply keeps the thirty-second step. `human_request_create` is retried the same way.
An admitted create that is still starting (`gptadmin_create_pending`, `retry: safe_same_key`) is retried
the same way, and so is a create that certainly sent nothing (`gptadmin_create_not_sent`, `effect: none`). An unknown outcome (`gptadmin_outcome_unknown`, `retry: forbidden`) is never repeated: the
workflow escalates at once through the keyed human request, asking a person to confirm manually whether the
new chat exists. The relay keeps these structured codes in its error text (`unwrap` in `fleet/relay/helpers.rs`).
Callback status reads that fail back off with the same schedule until the callback deadline.
`classify_relay_error` in `decide.rs` classifies both create and escalation errors.
If still pending fifteen minutes after reset (or the first pending response
when reset is unknown), it requests human review without assuming a child exists.
If the relay is unavailable at that point, the escalation is first written to
workflow state under `escalation:<create request_key>` as `{status: "pending", request}`,
where `request` holds the exact `session_ref`, `request_key` (`<create key>:undelivered`)
and question. It is retried every thirty seconds with that same keyed request,
for up to 120 attempts. Recovery does not create a new request: the owner returns
the stored request for an identical key and question, so a lost response is
reconciled by key. Once the human request ID is received, the state becomes
`{status: "done", request_id}`. A later run for the same event resumes a pending
escalation or stops at a done one; it never creates a second create or request.
If the owner holds STOP, the workflow records a warning and makes no fallback request.
Only a confirmed child starts callback monitoring. Before reset neither ordinary terminal turns nor watchdog
readiness can publish that enrollment. After reset the normal owner scan,
STOP checks, delivery lease and receipt reconciliation handle the callback.
The workflow observes the child's callback receipts; it never sends a second
copy. At reset plus fifteen minutes without an acknowledgement for that child
and parent it attempts a keyed human request on the child; if the relay is down, that escalation is persisted
and retried as described above. A confirmed create
alone does not prove callback enrollment. Check the outbox before any intervention.
With STOP held, `human_request_create` returns `human_stop_held`: no request is
created and the workflow makes no fallback request. If escalation is blocked,
contact the operator through the existing authorised support channel with the
run reference, leaving STOP in place.

The retry, deadline and escalation rules are pure data-in, decision-out functions
in `crates/herder/src/application/claude_web_parent/limit_handoff/decide.rs`,
with table-driven tests. The recipe calls `await decide(name, args)` with JSON data.
The engine accepts only `limit.model`, `limit.carry`, `limit.create`, `limit.reset`,
`limit.callback` and `limit.escalation`. The guest supplies clock readings and relay
observations. Decisions have no I/O or runtime registration. Replay uses the saved
answer or error even if a rule changes. `e2e_tests.rs` drives the recipe through a fake relay.

Save the updated recipe for new runs. Resume older runs with their saved source:
the old helpers still work there and the original journal positions stay unchanged.

For an unknown external effect inspect the original run and task receipt.
After independently verifying success, pass `reconciliation` in `workflow_resume`
with `source: "same"` and the saved binding, following the
[resume procedure](workflow-native-exec.md#named-steps-and-explicit-workflow-resume).
Do not submit a replacement event
or manually resend an unconfirmed callback. A stopped child retains its STOP.
