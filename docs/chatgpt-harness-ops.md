# ChatGPT harness: operations

This runbook describes the native Rust adapter in BezHarness, not the legacy
single-page TypeScript driver. Source baseline: c6c529442290d72eeda8db8cc1f6f2d178b93f07.
It describes repository behavior, not a verified live deployment.

## Transport and profiles

The harness exposes ChatGPT conversations as sessions through AHAP. The Rust
owner routes requests and maintains session identity and delivery receipts;
page-side JavaScript operates the composer and reads conversation state.
A browser account is not interchangeable with another account.

The intended extension route uses the signed-in Chrome profile and
`AHAP_BROWSER_TRANSPORT=herder-extension`. Configure the extension WebSocket
listener, account scope and token file using the protected owner profile.
UserIO is the compatibility route: when transport is omitted, a complete
UserIO descriptor is required. Direct CDP is an explicit isolated test or
legacy route, not an automatic fallback. See
[browser adapters](browser-chat-adapters.md) and
[runtime settings](browser-runtime-settings.md) for the exact fields.

Keep the profile directory at 0700 and the file at 0600. Never publish tokens,
browser IDs, private endpoints or account scopes. Verify the intended owner
and account before sending; list models from the actual profile rather than
assuming that a model available in another profile is supported here.
A missing or ambiguous binding is a configuration problem, not permission to
send through a different account.

## Session lifecycle and delivery

Create or resolve the session, select an available model, submit the input
with a request key, then read the resulting conversation. A first send must
bind to the new conversation using the adapter's witness/receipt logic.
An uncertain send is not equivalent to a rejected send: reconcile the
receipt and conversation before retrying. Do not blindly repeat a click.
For an existing foreign composer draft, see
[foreign draft recovery](chatgpt-foreign-draft-recovery.md).

## Tab capacity

The native browser adapter defines a cap of eight ChatGPT tabs per profile
in [tab_capacity.rs](../crates/herder/src/adapters/browser/tab_capacity.rs).
This is a profile capacity, not a global session count. At capacity the
adapter classifies tabs using its own records and leases. It attempts to
evict safe Herder-owned tabs, including empty/orphaned tabs and completed
conversations already read. Manual tabs are not automatic eviction targets.
Active leases and unfinished answers must be respected.

If no safe slot is available, the adapter polls for up to 60 seconds
(with additional bounded page-probe time). It then asks the owner rather
than silently abandoning creation. The AHAP error carries
`outcome=not_submitted` and `reason=chatgpt_tab_limit`; capable callers
receive ask details. See
[tab room](../crates/herder/src/adapters/browser/tab_room.rs) and
[AHAP tab limit](../crates/herder/src/adapters/ahap/tab_limit.rs).
Review the blocking tab, obtain the owner's decision and retry creation with
a fresh request key only after confirming that the previous attempt was not
submitted. Do not close unrelated manual tabs to make room.

## Automatic continuation

Distinguish recovery of a failed provider turn from autopilot continuation
of a successfully completed turn. Recovery preserves the original account,
chat, model and input and checks HumanStop and pending human requests.
A lost acknowledgement is reconciled through native readback.

Autopilot needs a verified terminal assistant turn, not merely an idle
browser. The ChatGPT turn classifier checks the expected user message,
rejects an intervening user message, and requires a successful assistant
completion with end_turn and a new assistant identity. Running, failed and
timed-out turns are distinct outcomes. See
[turn classifier](../crates/herder/src/adapters/chatgpt/autopilot_turn.rs).
Use the runtime autopilot policy and advertised adapter capabilities; do not
infer that a profile supports continuation merely from its model name.
Respect stop and human-request decisions before sending another prompt.

## Completion callbacks

An attributed child can request `on_complete: "notify_parent"` (default
for attributed sessions) or `"none"`. A root has no callback destination.
The parent must resolve to an authorized full session address. Completion
is independently readable even when callback delivery is delayed.

The callback contains child identity, terminal state, failure classification
when available and a bounded answer excerpt. The durable delivery path uses
a stable request key, leases and retry backoff; confirmed delivery closes
the row. The default failure warning threshold is five minutes, configurable
with `HERDER_CALLBACK_FAILURE_MINUTES`. See
[completion callbacks](rust-completion-callbacks.md).

An arbitrary ChatGPT MCP caller is not automatically a routable browser
conversation. Do not derive a chat route from anonymous MCP correlation
metadata. Use an explicitly validated binding where supported; see
[ChatGPT wake binding](chatgpt-wake-binding.md) for the historical compatibility
contract. Verify the installed native adapter's capabilities separately.

## Выкат раннера

The ChatGPT adapter and its page scripts run in the separate
`herder_native_stdio` binary. Rolling out `herder-http` does not replace it.
Build the runner and use the guarded unpaired rollout with
`python3 deploy/fleet/rollout-rust-http.py ... --chatgpt-runner PATH OLD_SHA256 NEW_SHA256 --apply`.
After rollout, verify that every running runner matches the built binary:

    python3 deploy/fleet/check-runners.py crates/herder/target/release/herder_native_stdio

The check must report `current` for every instance; `OLD` indicates a mismatch.
See [dev-release](dev-release.md) for the full rollout procedure.

Проверка: все четыре экземпляра (maha, pro100, maha-srv, pro100-srv) должны показать current.

## Operator checklist

| Symptom | Safe next step |
| --- | --- |
| Transport unavailable | Check the selected profile, listener and browser connection without printing secrets. |
| Wrong or stale account | Revalidate the binding; do not fall back to another account. |
| Tab limit | Inspect leases and ask details; follow the owner decision. |
| Send outcome unknown | Read the original conversation and receipt before retrying. |
| Autopilot stopped | Inspect terminal turn evidence, HumanStop and pending requests. |
| Callback missing | Read child terminal result, then inspect parent routing and durable delivery status. |

For isolated extension recovery acceptance, use the documented
`python3 tests/native/browser_adapter_smoke.py --bin-dir /path/to/bin --extension --recovery success`
stand. Also verify tab capacity, receipt reconciliation, stop behavior and
parent delivery in an isolated profile before claiming live acceptance.
Never use a production owner's personal chats as disposable fixtures.
