# ChatGPT native adapter repair — 2026-12-10

## Contract

Base: e6b9465f79e0b141fba769a16eb9873dd9b8f3e6 in megamen32/agent-herder. Work only in owned task branches. No merge or deploy. Format changed files only. Use newly created owned tabs. User initially prohibited repeating ambiguous sends. On 2026-12-10 the user explicitly authorized repeated test sends to accelerate the work. Record separate attempt keys and keep original unknown evidence; this is test authorization, not a change to automatic retry behavior.

## Ordered work

1. First send: expose adapter_refused reason; verify PONG on pro100 and maha with fresh keys; failure regression test. Implemented and tested; live acceptance blocked by disconnected profiles.
2. Maha second turn: fix activity/native read, live PONG then PONG2. Implemented and tested; live acceptance blocked by disconnected profiles.
3. Attachments: continue fix/chatgpt-attachments after checking ownership, live 10 KiB attachment and quoted answer. In progress in parallel with 4; preserve existing 32367021.
4. Parent callback: notify_parent with exact sender identity, answer arrives in owned test parent chat. In progress in parallel with 3 in a new owned worktree.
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

## Tasks 1/2 combined candidate

- Root HEAD before this status update: fa5960157abfb6e028e1af4517c2b9d1024162f3. Root branch fix/chatgpt-first-send-20261210 contains reviewed reason, upper projection, passive send and activity changes.
- Upper reason commit83a2fea2 was cherry-picked as51f99f12. Targeted integration RED2 -> GREEN3 (1/1); six focused Rust library checks passed. Generated create JSON text and structuredContent now agree after reason/callback projection. Legacy broad-test idempotency-conflict shape failure is pre-existing and not claimed green.
- Passive first text send commit8270f9f7 was cherry-picked as6b94d694. Pure observer22/22 and native fixture39/39 passed. It makes no observer requests and requires positive exact input admission; it does not claim assistant completion. Unsupported SSE shapes or Request-object preparation stay Unknown.
- Task2 owned branch fix/chatgpt-maha-activity-20261210, commit4141df1a7cd2991a0c80e43b67ef20dbbec9630d; cherry-picked asfa596015. Append-only test conflict was resolved by retaining all network fixtures plus all three activity fixtures.
- Task2 Node RED: provider error on inventory429 despite explicit exact-conversation generation state. Rust RED: two functional failures from anchor-first ordering and swallowed saved-target identity. GREEN:37/37 JS and3/3 Rust. Saved and cached owned targets verify exact route; stored-target account mismatches propagate; no user-tab search. Native status4 alone staysUnknown, explicit generation flags can decide, contradictory busy status and late Stop retain priority.
- Combined native+network JavaScript suite:64/64 passed. Log: /home/roomhacker/.cache/herder-chatgpt-fix-20261210/logs/native-network-activity.log.
- Task3 assigned to helper on user-named fix/chatgpt-attachments. Existing worktree was clean at32367021, an attachment fix atop e6. Preserve its history and validate upload bytes/readiness.
- Task4 assigned to helper in a new owned branch fromfa596015. Foreign dirty terminal worktree at e39eb02e is read-only reference, never reset or committed in place.
- User asked about central bezbrowser on44. Read-only source review supports one daemon with /mcp and /bridge. Existing44 daemon is0.4.2 with one local connected profile; pro100/maha absent. Proposed hostname currently has certificate name mismatch and HTTP502. No migration, DNS, TLS, service, extension or bootstrap changes made.


## Current checkpoint: verified build, tasks 3/4, and ingress

- Tasks 1/2 candidate built from dfe9074489030f822bcdc0b7fe24b4c62bde075a. Pinned private executable: binaries/herder-browser-dfe90744; SHA256 05cd1a3be53ca3e2191eca1ecbcd7a60d49d4d7ea3edc2c95ecd8c5175e54ce3. Cargo JSON artifact path, mtime and source HEAD verified in logs/build-first-two-receipt.json. Nothing installed.
- Direct GPTAdmin shell:server-100 returned, verified hostname roomhacker-server-100, uid1000 and exact owned branch/HEAD before further writes. No service changes by this task.
- Task3 reproduced fill success followed by click refusal: the uploaded batch was not stored in the composer witness. Targeted Node attachment cases passed8/8; final transport/digest Rust checks continue. Review also requires preserving unknown outcomes and checking the pre-input outside-submit boundary.
- Task4 reproduced dropped ChatGPT completion metadata and missing exact native terminal evidence. Additional functional fixture exposed missing callback route registration in single AHAP owner and encoded-receipt versus raw-input callback-key mismatch. Targeted fixes/tests continue in fix/chatgpt-parent-callback-20261210.
- Current Mac bezbrowser browser_status is still browsers=[] with pendingCommands=0, read through its registered MCP endpoint. Repeated live test sends are now authorized, but no profile is available for them yet.
- Read-only ingress evidence: OpenWrt WAN443 DNATs to HAProxy at192.168.2.1:19443. /etc/haproxy-became.cfg routes bezbrowser-node-*.t.gptadmin.bezrabotnyi.com to192.168.2.100:443; the proposed bezbrowser.bezrabotnyi.com is absent and follows HAOS192.168.2.101:8443.
- nginx100 stream config /etc/nginx/stream.d/server100-direct443.conf forwards normal SNI to127.0.0.1:8444. Its t.gptadmin vhost proxies the existing bezbrowser-node route to FRP127.0.0.1:8079.
- nginx44 already runs in portable-nginx-runtime with host networking, config /var/lib/portable-nginx/current/nginx.conf. Existing lane192.168.2.5:18444 forwards to127.0.0.1:18445; the latter expects PROXY protocol and terminates TLS. The stream currently allows HAOS192.168.2.101 only. Ports80/443 belong to Xray.
- A direct new-domain SNI route to nginx44 is feasible using that separate lane, with compatible PROXY forwarding, router allow entry, domain/certificate and bezbrowser Host/publicUrl configuration. Existing daemon44 listens127.0.0.1:17865 and supports /mcp + /bridge. This is a proposal only; no migration/deploy/DNS/TLS/bootstrap changes.


## User priority change: central Bezbrowser fleet first

The user clarified that Bezbrowser itself must first be configured at one address, updated across the fleet, and released with automatic updating. Finish Herder afterwards. Deployment authorization now covers Bezbrowser and its required ingress; Herder still must not be merged or deployed.

Herder is parked with all task work preserved:
- Root integrated original attachment32367021 as7cb1464d and callback core1f31d7dc as8a06d31b. This combined branch is NOT a verified final candidate.
- Task3 correction74f8f65c7fc3a15de563fece72c7c5c473b992cf is pushed on fix/chatgpt-attachments, clean. Root still must cherry-pick only74f8 over its adopted baseline, preserve bounded reason errors and text-only network strategy. Node targeted8/8 then4/4 passed; four Rust upload/digest cases remain unverified after cold compile timeout600s. No live attachment acceptance.
- Task4 finalae849b571f247983166e1a49b5da71c7e50ff214 is pushed on fix/chatgpt-parent-callback-20261210, clean. Root still must cherry-pickae849 over core1f31. Four Rust unit checks passed. Actual owner fixture proved correct terminal text/outbox/parent attribution, then exposed loss of full chatgpt:: native parent ID during alias normalization. Final exact-ID correction is committed but not rebuilt/tested. Existing callback excerpt limit600 characters is unchanged.
- Warm Task4 worktree /home/roomhacker/herder-worktrees/chatgpt-parent-callback-20261210 is handed to root with no running owned tests/builds. Actual Cargo build-dir /srv/storage/cargo-builds/6e/ef67b1ee482203 can be reused by creating Task5 branch in place after resumption.
- Task5 remains unimplemented. Use ScopedMessageReader workflow observation boundary and AHAP NativeTurnReader with native_message_id_from_receipt. Echo exact encoded workflow receipt, observe decoded native input ID; never satisfy a requested turn from later unrelated user text.
- Latest Mac recon: daemon0.4.2, actual maha worker manifest0.3.2 and pro1000.4.0. Persisted ws://127.0.0.1:17865/bridge, browser IDs and per-daemon key comparison match. Chrome has no TCP connection to17865; no evidence supports an alternate daemon destination. Saved state cannot establish in-memory worker lastError.
