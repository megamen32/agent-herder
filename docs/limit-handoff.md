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
The route is owner state; event data cannot select a relay, instance or model.
The create key carries the reset into durable callback enrollment. While queued,
the workflow checks the same create with the same key every thirty seconds.
If still pending fifteen minutes after reset (or the first pending response
when reset is unknown), it requests human review without assuming a child exists.
Only a confirmed child starts callback monitoring. Before reset neither ordinary terminal turns nor watchdog
readiness can publish that enrollment. After reset the normal owner scan,
STOP checks, delivery lease and receipt reconciliation handle the callback.
The workflow observes the child's callback receipts; it never sends a second
copy. At reset plus fifteen minutes without an acknowledgement for that child
and parent it attempts a keyed human request on the child. A confirmed create
alone does not prove callback enrollment. Check the outbox before any intervention.
With STOP held, `human_request_create` returns `human_stop_held`: no request is
created and the workflow makes no fallback request. If escalation is blocked,
contact the operator through the existing authorised support channel with the
run reference, leaving STOP in place.

For an unknown external effect inspect the original run and task receipt.
After independently verifying success, pass `reconciliation` in `workflow_resume`
with `source: "same"` and the saved binding, following the
[resume procedure](workflow-native-exec.md#named-steps-and-explicit-workflow-resume).
Do not submit a replacement event
or manually resend an unconfirmed callback. A stopped child retains its STOP.
