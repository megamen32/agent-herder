# Fake bezbrowser (CI fixture)

`fake_bezbrowser.mjs` is a stdio MCP server that stands in for bezbrowser. It
drives the same headless Chrome that `browser_adapter_fixture.mjs` starts,
over CDP. The pure decisions (leases, tab limit, tool envelopes, key events)
live in `fake_bezbrowser_core.mjs` and are covered by `node --test`.

## How herder reaches bezbrowser

- Transport: `AHAP_BROWSER_TRANSPORT=bezbrowser`, `AHAP_BROWSER_ACCOUNT_SCOPE`
  (64 hex chars), `AHAP_BEZBROWSER_CONFIG` (absolute path). The env must be
  exactly these three keys (`adapters/browser/mod.rs`, `validate_native_browser_env`).
- Config (`application/browser_mcp.rs`, `load`): JSON, `deny_unknown_fields`.
  Fields used: `browser_id`, `stdio_command` (argv, validated as labels), `client_id`
  (default `herder-browser`). The file must be mode `0600` (no group/other bits),
  owned by the running uid, and not reachable through group- or world-writable
  ancestors.
- Client: spawns `stdio_command` followed by `--client-id <id>`. Sends
  `initialize` (id 1), `notifications/initialized`, then one `tools/call` at a
  time, `{name, arguments}`. Only `result` is read; the tool payload is
  `structuredContent`, or else `content[0].text` parsed as JSON
  (`browser_chat_parent.rs`, `parse_tool_response`).
- Tool error: `isError: true` plus `structuredContent.error.code` becomes
  `browser_chat_tool_error` with that code as the message. A JSON-RPC `error`
  becomes `browser_chat_rpc_error`.
- Sandbox note: herder checks every ancestor of its own binary. Building into
  `/tmp` fails locally (`invalid or untrusted scoped launch profile`) because
  `/tmp` is world-writable. Copy the binaries to a root-owned, non-writable path
  first. CI's `$RUNNER_TEMP` is not affected.

## Tools herder calls (name, arguments, response read)

| Tool | Arguments | Response herder reads |
| --- | --- | --- |
| `browser_tabs` action `list` | `browserId` | `tabs[]` with `tabId`, `url`, `leased`, `owner`; `leases[]` with `tabId`, `owner`, `leaseId`. |
| `browser_tabs` action `create` | `browserId`, `url`, `active`, `owner`, `ttlMs` | `tab.tabId` plus `lease.leaseId` (`created_lease`). |
| `browser_tabs` action `close` | `browserId`, `tabId`, `leaseId` | ignored. |
| `browser_tab_claim` | `browserId`, `tabId`, `owner`, `ttlMs`, optional `leaseId`, `sessionId`, `expectedRoute` | `lease.leaseId`; `sessionId` optional. |
| `browser_tab_release` | `browserId`, `tabId`, `leaseId` | ignored. |
| `browser_tab_label_set` | `browserId`, `tabId`, `windowId`, `leaseId`, `routeKey` | `bound: true`. Only used when `routeLabelsVersion >= 1`, so the fake omits that field. |
| `browser_cdp` | `browserId`, `tabId`, `leaseId`, `method`, `params` | the raw CDP `result` object. |
| `browser_evaluate` | `browserId`, `tabId`, `leaseId`, `expression` | `{result: {value}}` (Runtime.evaluate, by value). |
| `browser_type` | `browserId`, `tabId`, `leaseId`, `text`, optional `selector`, `clear` | any. |
| `browser_key` | `browserId`, `tabId`, `leaseId`, `key`, `code`, `modifiers` | any. |
| `browser_files_upload` | `browserId`, `tabId`, `leaseId`, `selector`, `files[]` | any. Not implemented: the fake answers `UNSUPPORTED`. |
| `browser_status` | `action` | `browsers[]`. |
| `browser_script_save` / `browser_script_events` | ... | stubs (`{}`, `{next:0,events:[]}`). |

## Error codes

The herder keys on the mapped error code and on `TAB_NOT_FOUND` or
`ROUTE_MISMATCH` in the message (`browser/refusal.rs`). It treats every other
tool error as a generic `browser_chat_tool_error`. The codes this fake emits
(`TAB_LIMIT`, `TAB_LEASED`, `LEASE_INVALID`, `NO_SUCH_TAB`) are fake-only, chosen
for readable failures. The real bezbrowser codes are not in this repository.
`PROFILE_IN_USE` does not appear anywhere in the code.

## Local and CI prerequisites found while running

- The tab-guard lock is created under `/run/user/<uid>` (`tab_open.rs`,
  `create_guard`), a hard-coded path, not `XDG_RUNTIME_DIR`. Without that
  directory the owner fails with `scoped browser operation unavailable`.
  Locally: `install -d -m 700 /run/user/$(id -u)`. CI runners normally have it,
  but the workflow should create it explicitly.
- The page-side passive read (`chatgpt/native.js`) needs
  `document.documentElement.dataset.themeAccountId` and `themeUserId`, as the
  real ChatGPT document has them. The fake sets them on each attached page
  (`themeScript` in the core). The fixture page does not, and the fixture file
  is already past the size limit, so it is not edited.
- Under bezbrowser, a display-only read is cache-only
  (`chatgpt/native/rendered.rs`, `cache_only`). It returns `error: "cache"`
  until the page's own history GET has been observed after the read hook is
  installed. The fixture page never makes that GET, so the first send
  completes (the reply appears in the fixture) but the owner waits on that
  cache until its deadline.

## Status

- `fake_bezbrowser_core.test.mjs`: 47 table tests, passing.
- `bezbrowser_smoke.py`: NOT passing yet. Delivery: first send reaches the
  fixture, the owner then polls the cache until the 75 s task deadline. Tab limit:
  the refusal is `outcome_unknown` rather than a readable tab-limit message.
  Both come from the same cache-only read. It is not wired into CI for that
  reason. The CI step runs only the core unit tests.
- Watchdog and auto-continue (`protocol/watchdog.rs`, `watchdogObserve`) are
  the next step. Their observer is what fills the cache above. Uploads and
  labelled routes are out of scope for this fixture.

## Watchdog observation (bezbrowser_watchdog_smoke.py)

- `--flag-dir DIR` is read on every call. File `hide-tabs` unmounts every page from
  the tab list (observer answers `no_mounted_tab`). File `busy` refuses every lease
  claim with `TAB_LEASED` (observer answers `read_failed`).
- `bezbrowser_watchdog_smoke.py` phases: `observed` FAILS on purpose (see below),
  `unmounted` and `scope_busy` pass. It is NOT wired into CI.
- `observed` finding: the display read (`session_status`, `statusOnly`) claims the
  writer tab without a lease id, while the same owner's writer lease still holds it,
  so every attempt gets `TAB_LEASED` and the RPC answers `source_unavailable`.
  Expected: the settled reply is visible. Location: `adapters/browser/protocol/watchdog.rs`
  (display branch, `observe_cached` error mapping at lines 39-42) and
  `adapters/chatgpt/passive.rs` (`claim_bezbrowser` call, around line 494).

