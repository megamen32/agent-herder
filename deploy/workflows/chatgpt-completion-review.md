# ChatGPT completion review

`chatgpt-completion-review-v1` prepares canonical Herder calls. It has no trigger
and no background run. `wait_register` wakes the one existing OpenCode Sol
session, and that reviewer uses its own scoped MCP grant to deliver a bounded
continuation. The workflow runner does not borrow the owner's browser or session
permissions.

## Install and read back

From the checkout with `npm ci` complete, run against your intended, authorized
Herder MCP endpoint:

```sh
AGENT_HERDER_HTTP_URL=https://agent.bezrabotnyi.com/mcp \
  node deploy/workflows/install-chatgpt-completion-review.mjs
```

Use the existing secure environment for `AGENT_HERDER_HTTP_TOKEN` if that endpoint
requires it; select a specific workflow owner with `AGENT_HERDER_WORKFLOW_INSTANCE_REF`
when needed. The installer reads first, saves only when the name is absent, and
verifies the exact source and absence of triggers. A retry reports `installed:false`
with the same SHA-256. A different existing definition is refused. `waits_armed:false`
means the installer performed no arming; it does not report on pre-existing waits.

## Arm an explicitly approved turn

Before arming, confirm the ChatGPT owner advertises `getSessionTurn` through the
Rust browser adapter and that `session_context` on the exact canonical reference
reports `native_turn: {turn_id, status:"running"}` and `human_stop.held:false`.
`session_context` runs one selected-conversation read for this proof. A legacy
UserIO adapter, `source_unavailable`, or no turn proof is a blocker. Do not infer a
route or a turn from an idle status, a list result, or a chat title.

Use the existing named OpenCode session verified as GPT Sol and its canonical
Herder session reference. The same authorized Herder principal needs write access
to that reviewer for the wake and read/write access to the exact ChatGPT reference
for review and response. For a pre-existing ChatGPT thread, an explicit protected
profile entry and the matching single-session enrollment receipt are documented
in [Enroll existing chats explicitly](../../docs/zai-browser-autopilot.md#2-enroll-existing-chats-explicitly).
Do not enroll an additional thread or change a grant without the lead's approval.
For disposable threads already created through the native owner, reuse the existing
create/registration binding. `session_resolve` and `session_context` read back the
native ID and canonical reference under those grants. Receipt loss or a refused
grant does not authorize an alternate path.

Run the workflow with the output of the one initial review (at most ten rows).
Supply the real reviewed references; the placeholders below are illustrative:

```json
{
  "action": "plan",
  "reviewer_session_ref": "canonical-sol-reference",
  "reviews": [
    {"thread":{"session_ref":"canonical-a","native_session_id":"chatgpt::a"},"status":"active","turn_id":"native-input-a"},
    {"thread":{"session_ref":"canonical-old","native_session_id":"chatgpt::old"},"status":"active",
     "handoff":{"resolved":true,"thread":{"session_ref":"canonical-new","native_session_id":"chatgpt::new"},"turn_id":"native-input-new"}},
    {"thread":{"session_ref":"canonical-b","native_session_id":"chatgpt::b"},"status":"unclear"}
  ]
}
```

Use `workflow_run` with this object as `args`, then read `workflow_status`.
The result is a plan. The lead submits only the authorized `calls` verbatim;
inspect each canonical target beforehand. The durable wait rechecks the exact
input is still running at admission. Record the `rule_ref`, reviewer, dependency,
captured turn, and `armed` or already-confirmed readback. A retry uses the same
request key and cannot substitute another turn. If evidence changes, do not
silently replace it with a newer turn. A handoff excludes the predecessor; an
unresolved handoff or contradictory successor cannot be armed.

## Verify the wake and continuation

First perform the authorized disposable canary: arm while one real disposable
ChatGPT turn is running, let it finish, and observe a single application of the
stored wait in the existing disposable Sol session. Ensure the reviewer reads
the exact ChatGPT turn and returns `accepted`, `incomplete`, `unclear`, `blocked`,
or `human_stop`. Only `incomplete` can produce a continuation. The reviewer
reads the persisted `automation_get` proof, `deliver_receipt`, and a fresh
`session_context`, then passes all three to the same workflow with `action:"continue"`.
The returned call is tied to the same canonical source and a stable native event key.
`deliver_receipt` must prove the key has no prior intent before the first send. After sending, read
the same receipt and confirm the native user message in that same disposable
ChatGPT thread; a pending or unknown receipt is never permission to send again.

Capture the completed native input ID, wait reference, confirmed wake receipt,
existing reviewer session reference, and confirmed same-thread delivery receipt.
Arming a reviewed real thread requires separate lead authorization after this
canary. Waits are one-shot; the reviewer never registers a new wait on its own.
