# Rust bezbrowser completion: rollout and disposable acceptance

## First check: installed route

Server-100 readback on 2026-12-09: `agent-herder.service` directly runs the release
`7c2735688058e66d1ea2c3538c8b707c54930bef/herder-http` with four explicit
`--trusted-owner-profile` arguments. Its ChatGPT argument selects
`profile-browser-diagnostic-a7fbc548-chatgpt.json`, with an AHAP script and `userio`
transport. This binding cannot provide the checked-in Rust `getSessionTurn` path.
The Mac Default and its task-owned tab are confirmed by the lead; this confirms
the browser route, not a native turn read through Herder. The production inventory
is blocked on the provider restriction, so there is no real-thread arm list.

## Smallest candidate

1. Build the audited feature source as `herder-http` through the existing guarded
   Rust HTTP release path. The native browser and its `Runtime.evaluate` payload
   are part of this binary; `herder-browser` and `herder_native_stdio` expose the
   same adapter in a disposable stand. Record the candidate SHA and artifact
   digest. Keep the existing OAuth configuration and this work separate from the
   connector callback release or reconnect.
2. Stage one protected `kind: "chatgpt"` owner profile: installed Rust core as
   `owner.executable` (`herder_native_stdio` or `herder-browser`, no
   `ahap_script`/`ahap_base_url`), intended `cwd` and `code_home`, and the same
   authorized principal as the existing OpenCode owner. The three `ahap_env`
   fields are exactly `AHAP_BROWSER_TRANSPORT=bezbrowser`,
   `AHAP_BROWSER_ACCOUNT_SCOPE=<verified 64-character lowercase scope>`, and
   `AHAP_BEZBROWSER_CONFIG=<absolute protected descriptor>`.
3. Use the existing authorized Mac Default descriptor, once its exact browser
   and account pin are attested. On server-100 the existing configured descriptor
   is `$HOME/.config/agent-herder/browser-chat.json` (owner-owned, canonical,
   mode `0600`, stdio with a browser selector). The Rust loader expects
   `browser_id` (or `routes["*"].browser_id`) and exactly one of `stdio_command`
   or `endpoint` with `token_file`. Prefer the established stdio route and prove
   the service user can reach it noninteractively. Keep profile and descriptor
   under trusted parents; never put tokens or session cookies on the command line.
   The existing bezbrowser extension needs its same connected profile, an
   allowed `browser_tabs`/`browser_tab_claim` lease, and `browser_cdp` carrying
   `Runtime.evaluate` on exact Herder-owned targets. No Agent Herder MV3
   installation, browser restart, or change to the Mac profile is required for
   this transport. The separately tested Herder MV3 bundle is for
   `herder-extension` only.
4. First prove the candidate under an isolated protected authority and private
   loopback listener. For a subsequently authorized production activation, the
   existing direct Rust HTTP launcher supports explicit profile arguments:
   `deploy/fleet/rollout-rust-http.py --trusted-owner-profile <profile>` for
   **each** retained owner and the reviewed replacement ChatGPT profile. Confirm
   exact legacy binding/authority continuity and any draft-route aliases before
   replacing the legacy owner; if that cannot be proven, stop and review the
   migration separately. Do not select two owners for the same account or add
   grants as a configuration workaround. Retain the former full launch and
   profile set for rollback. The separate `launch-v1-core.py` selector path
   currently omits `bezbrowser` from its native allowlist, and
   `process-leases-candidate.py` registration assumes a Herder extension token
   and listener. They would need a narrowly validated bezbrowser profile path if
   selected later; the observed direct Rust HTTP launch does not use them.
5. After a separately authorized activation, verify the installed executable,
   selected profile, reported `getSessionTurn` method and `session_context.native_turn`
   on the approved disposable binding. Only then read `workflow_get` normally;
   install/read back the inert source on that compatible owner if authorized.
   A cooldown, denial, missing capability, or unknown result does not authorize
   a second route, another attempt, or arming. Roll back through the retained
   launch receipt if the new binding breaks an existing route.

## One disposable canary packet

The lead supplies the exact approved Rust ChatGPT owner, disposable canonical
ChatGPT reference, and **existing** disposable OpenCode Sol reference
(`opencodex/gpt-6.2-sol`). Confirm the exact bindings and scoped receipts under
the existing principal, no held Human STOP, and no existing callback/autopilot
in either disposable session that would duplicate this test. If a chat draft
is needed, a separately authorized `session_create_named` on that exact Rust
owner makes one draft without a prompt. Reuse its returned binding only; never
infer an existing thread from its title. Do not create or enroll a reviewer here.

- Start one synthetic turn on the disposable thread under an agreed stable
  delivery key: “Write 120 numbered lines, each containing the words `disposable
  completion review test only`. Finish with `PHASE-ONE-DONE`. Phase two is complete
  only after a later instruction produces `PHASE-TWO-DONE`. Use no tools.”
- Read the confirmed first delivery and `session_context`, then pass the exact
  `running` input to the installed workflow and register only the resulting
  `wait_register` call to the approved Sol reviewer. If the turn already ended
  before the first admission, record the miss and stop. A duplicate registration
  uses the same key and must return the same rule.
- Let the turn finish naturally; record `automation_get` with the exact input
  and confirmed wake and the one native wake in Sol. Sol verifies phase two is
  missing and, via the installed workflow and a missing prior receipt, sends
  one instruction: “Reply with PHASE-TWO-DONE only.” Read the confirmed
  `deliver_receipt` and the resulting native user input on the original disposable
  ChatGPT route. Stop after the receipt; do not rearm on the second turn.

The isolated regression loads the newly built Herder extension in disposable
Chrome against a loopback provider fixture and reaches the changed Rust owner
through MCP. It asserts the same input is running and completed, reports no
proof while idle without a final reply, and performs no chat list or send for
those observations. It does not substitute for the disposable live Mac receipt
above, and no real-thread waits are authorized by it.
