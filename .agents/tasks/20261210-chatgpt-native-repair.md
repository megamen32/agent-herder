# ChatGPT native adapter repair — 2026-12-10

## Contract

Base: e6b9465f79e0b141fba769a16eb9873dd9b8f3e6 in megamen32/agent-herder. Work only in owned task branches. No merge or deploy. Format changed files only. Use newly created owned tabs. Never repeat an ambiguous send; reconcile its original key.

## Ordered work

1. First send: expose adapter_refused reason; verify PONG on pro100 and maha with fresh keys; failure regression test. In progress.
2. Maha second turn: fix activity/native read, live PONG then PONG2. Pending.
3. Attachments: continue fix/chatgpt-attachments after checking ownership, live 10 KiB attachment and quoted answer. Pending after 1/2.
4. Parent callback: notify_parent with exact sender identity, answer arrives in owned test parent chat. Pending; parallel with 3.
5. Workflow ask route instance chatgpt-pro100: wait for terminal turn and return final answer. Pending after 3/4.

## Task 1 evidence

- Root worktree: /home/roomhacker/herder-worktrees/chatgpt-send-20261210, branch fix/chatgpt-first-send-20261210.
- Diagnostic branch: fix/chatgpt-send-reasons-20261210; independent helper owns reason propagation and tests.
- Installed baseline browser binary SHA256: 3d0b6d5416803398a83ac3f7669cd640872a97c9e655add101bf9c3ee1e31e92. Binary provenance is not inferred solely from its timestamp. Separate exact-base build runs in private target directory.
- Fresh pro100 request chatgpt-first-send-20261210-1508-pro100-01 returned not_submitted. Native draft chatgpt::draft%3A30d269fb-3738-4e2b-87a7-f25e64c3d297. No resend.
- Diagnostic pro100 request chatgpt-first-send-20261210-diagnostic-pro100-01 returned not_submitted. Native draft chatgpt::draft%3A4c981374-a59c-4b6d-9892-65273e914364. No resend.
- Sanitized readback: composer is visible, empty, writable, and inside a form; mode Chat; files empty. baseline returns provider error before witness/fill.
- Read-only inventory observation: GET /backend-api/conversations returns HTTP 429. No rapid retries.
- git diff 03ff6957..e6b9465f does not change composer.js or browser/sessions.rs; only five native activity lines and their fixture test differ. Newer b5eaf662 changes Claude callback composer selection and is unrelated to first ChatGPT send.

## Private candidate evidence

Run artifacts: /home/roomhacker/.cache/herder-chatgpt-fix-20261210/. Each AHAP operation is recorded before send; a persistent worker never replays started files. Only owned processes/tabs are closed. No scope values or secrets are recorded in this report.

## Checkpoint: passive network send and access

- Root reason commits: 5f86ffd6 and 746b3c83e803d5d3113e9e6df15166f1d4cc34e4, reviewed cherry-picks of c9111b00 and 86b581e52 from origin/fix/chatgpt-send-reasons-20261210. Closed reason codes preserve no-send versus unknown boundaries. Before-send 429 test records zero input/click; post-click 429 remains unknown.
- Upper AHAP/MCP reason projection is being completed on the diagnostic branch. A genuine RED test observed Null instead of native_adapter_refused. A text/structured envelope parity defect found in review is being corrected before GREEN/commit.
- Exact-base binary built successfully from e6b9465f. Private path: /home/roomhacker/.cache/herder-chatgpt-fix-20261210/binaries/herder-browser-e6b9465f. SHA256: 709344ead23f354511b6477faa1ace57ef5eafd160f58c72c4e5243d361863e1.
- Root candidate build at 746b3c83 completed in 12m17s; log: logs/build-reasons.log. Pinned binary: binaries/herder-browser-746b3c83, SHA256 db28b23962999b97b303c7f47693b2ccfc0fe7548ca9d4eabf2b27df10acdc2c. It is not installed or deployed.
- Maha original first-send key chatgpt-first-send-20261210-maha-01: baseline and fill succeeded; exactly one Send click was observed, followed by Stop and cleared editor. Original response was admissionUnknown, retryable=false. Native draft chatgpt::draft%3A8923456e-b341-4541-a644-a32db7846009. Original-key reconciliation returned [] without another send. Preserve this attempt; never resend it. Evidence: diagnostic-read-maha-01.
- User requested reading original network activity instead of relying on DOM polling. Passive observer worktree: /home/roomhacker/herder-worktrees/chatgpt-passive-send-20261210, branch fix/chatgpt-passive-send-20261210 at base 86b581e52. Observe the site's one original fetch and a bounded response clone; no observer HTTP requests. Require exact user ID/text or correlated assistant proof; HTTP 200 / a bare chat ID alone is insufficient. DOM still guards the editor and single Send click. Distinguish admission from final answer.
- Review found Request-clone timing and response-clone cancellation edge cases; fix and regression tests required before integration.
- GPTAdmin direct server-100 catalog became stale during the task. Existing authorized Mac -> SSH server-100 route was verified against root worktree HEAD and uid1000; no services or routes changed. Work resumed there.
- Both browser profiles are currently absent from browser_status through the original adapter stdio configuration. Live reconciliation/acceptance is blocked on their reconnection. No browser restarts, extension changes, or user-tab operations performed.
- Task2 investigation: Sessions::activity currently asks anchor inventory before reattaching the stored owned writer; an inventory error prevents reaching that writer. Preserve account/route binding and test the failing inventory path when correcting order.
