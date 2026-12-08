# ChatGPT (chatgpt.com) as a full Herder harness — plan (2026-12-07)

Owner ask: the ChatGPT web adapter (not Codex) must work as a full harness:
create / deliver / session / wait, usable as a workflow step, and callbacks
must work both **from** it (its turn finished -> parent notified) and **into**
it (a child's completion is typed into the ChatGPT chat).

## Facts found (07.12)

- Live instance `chatgpt-userio-vk-browser` (server-100) is the legacy TS AHAP
  runner over the "userio" transport (msg.bezrabotnyi.com, agent vk-browser).
  It is dead: `sessions list` -> `source_unavailable`.
- The Rust browser owner (`herder-browser`, `crates/herder/src/adapters/browser`
  + `adapters/chatgpt`) already implements create / send / read / drafts /
  guarded recovery over a `PageConnection` with two transports: `Direct` (CDP
  websocket) and `Extension` (Herder MV3 extension). Neither has a live browser.
- bezbrowser (owner's existing, working Chrome extension, Mac M1, profile
  browserId `8aff552f-38b0-498f-9f79-80a5c4ead067`) is reachable from server-100
  as `ssh macm1 <node> <cli.mjs> stdio --config <server.json>` (see
  `/home/roomhacker/.config/agent-herder/browser-chat.json` `stdio_command`).
  Verified 07.12: in a new inactive tab chatgpt.com is **signed in** (plan
  prolite), and raw CDP works through bezbrowser `browser_cdp`
  (`Runtime.evaluate` with awaitPromise/returnByValue).
- bezbrowser tools used here: `browser_tabs` (list/create/close; create returns
  `{tab:{tabId}, lease:{leaseId}, sessionId}`), `browser_tab_claim` (renew
  lease, ttlMs), `browser_cdp` (browserId, tabId, leaseId, method, params).
- `application/browser_chat_parent.rs` already has a pure `BrowserMcp` trait
  with stdio (`stdio_command`) and HTTP edges for bezbrowser — reuse it.
- Callbacks: `completion::callback_route` serves any parent whose
  `{hostId, harness}` matches a binding of this process, so once a `chatgpt`
  binding is live, a child's completion is delivered into the ChatGPT chat by
  the generic outbox. Workflow `ask` with `instance` polls the child via the
  generic messages read, so it works once create + messages work.

## Work items

### A. bezbrowser transport for the Rust browser owner (one PR)
1. `PageConnection::Bezbrowser { mcp, browser_id, session_id, tab, lease, created, identity }`.
   - `claim(None)` -> `browser_tabs create {url: provider origin, active:false, owner:"herder-chatgpt"}`;
     `claim(Some(target))` -> `browser_tab_claim` on that tab id.
   - `site()` / `location()` / `href()` / `evaluate` -> `browser_cdp Runtime.evaluate`
     with the same `direct_expression()` as `Direct` (awaitPromise, returnByValue).
   - `list_targets` -> `browser_tabs list`; `close_created_target` -> `browser_tabs close` only when `created`.
   - Renew the lease (`browser_tab_claim`, ttl 5 min) before each command when < 60 s left.
   - Never touch a tab Herder did not create or claim by id (owner rule: never the user's own tab).
2. One long-lived MCP stdio child per owner process (not one ssh per call); restart it on EOF;
   an uncertain write (send) after a transport drop returns `Unknown`, never re-sends.
3. Env/profile binding: `AHAP_BROWSER_TRANSPORT=bezbrowser`,
   `AHAP_BEZBROWSER_CONFIG=<abs path to JSON {stdio_command | endpoint+token_file, browser_id}>`,
   `AHAP_BROWSER_ACCOUNT_SCOPE`. Extend `validate_native_browser_env` and
   `scoped_profile.rs` validation. No token in env or logs.
4. Attachments: if the Direct path needs host file paths (`DOM.setFileInputFiles`),
   use an in-page DataTransfer from base64 instead; if that is too big for this PR,
   reject attachments with a clear `unsupported_attachment` error.
5. Tests: unit tests with a fake `BrowserMcp` (tab create/claim/cdp/close, lease renew,
   drop during send -> Unknown, never closes a non-created tab).

### B. Make it a full harness (second PR, after A merges)
1. Herder-created ChatGPT sessions learn who they are: the first prompt of `create`
   gets a short header with their `sender` block `{hostId, harness:"chatgpt", nativeSessionId}`
   and one line on how to pass it to herder `create`/`deliver` (ChatGPT reaches Herder
   through its connector, which carries no conversation id).
2. Turn completion for chatgpt sessions feeds `on_complete=notify_parent` (from it).
3. A child created with a chatgpt `sender` gets its completion typed into that chat
   (into it) via `callback_route` — test that the route resolves for harness `chatgpt`.
4. Workflow: `ask(prompt,{route:[{instance:"<chatgpt instance>"}]})` and
   `deliver`/`callback` to a chatgpt session work; add a test.

### C. Deploy + live integration test (Claude)
- New owner profile `chatgpt-m1-bezbrowser` (kind chatgpt, executable herder-browser,
  transport bezbrowser) added to herder-http `--trusted-owner-profile`; retire
  `chatgpt-userio-vk-browser` after the new one passes.
- Live gate (main gate): create a ChatGPT session ("reply PONG"), read the answer;
  workflow with an `ask` step on the chatgpt instance; a ChatGPT-created Codex child
  whose completion appears in the ChatGPT chat; a chatgpt child of a workflow with
  notify_parent. All in Herder's own inactive tabs.

## Out of scope here
- Fast install / enable / disable of Chrome extensions in any profile (owner wants it;
  bezbrowser already has `browser_extensions` + `browser_profiles`) — separate task.

## PR #219 follow-up — 2026-12-08

- Owner: Codex. Proof: commit `172ca899`, focused Rust and Node tests, the local
  Codex/OpenCode recovery harnesses, and the PR `FIX-219c` comment.
- Fixed: token permissions, stdio polling errors and session reset, normalized
  ChatGPT readback, late witness-route recovery, idempotent ChatGPT binding,
  Zai Unknown-tab retention, and attempt-bound witness tickets.
- B was not reproduced after comparing the changed recovery paths with
  `origin/main`; the exact Codex and OpenCode fixtures passed without a behavior
  change in that path. Mac M1 live smoke stayed skipped because the browser host
  was offline.
