---
name: native-recovery
description: Repair Agent Herder's Rust auto-resume when an existing Codex, OpenCode or browser adapter chat has to be continued by hand after a failure (автовозобновление, «чат не продолжился сам»).
---

# Technical continuation of a chat

Start with the chat the user named and its last unfinished turn. Keep the status of the working owner, the last native input/turn and the receipt that already exists. For an old task, first read its working branch and the last result of the test stand. Tell the native trigger `goal` (the source of a Codex turn already begun) from Herder's Goal state: the first can identify a turn for recovery, the second drives new work in autopilot and is not a recovery gate. Repeat a check only if the code, artifact or input event changed, or a concrete defect was found in the check itself.

The owner's guideline for one such defect is 30 minutes. In the first five, locate the boundary where the retry was lost. Then reproduce one case on the fake model, fix that boundary and repeat the same test. Use the rest for the build, the regular release or checking a concrete obstacle. When the time is up, report the result reached and the action that changes the situation.

1. The flow goes through Rust `SessionRecovery`. Check the original chat, model and provider, the number of accepted inputs and the receipt. Goals and the choice of the next task belong to autopilot. An explicit HumanStop stays until the owner lifts it. A transport interruption or an unknown cause of a technical error means unfinished work. Reconcile an unavailable receipt against the existing attempt. A fallback is allowed after a proven failure of the retry, if the adapter supports it, the project allows it and quota is available.
2. Use the fixture commands from `.github/workflows/fleet-session.yml`; they need Linux, bubblewrap, loopback-only network namespaces, pinned Codex/OpenCode and Rust binaries. Codex:

   ```sh
   python3 -uB tests/native/codex_recovery_stand.py --codex "$codex_bin" --owner "$owner_bin" --same-route-429
   python3 -uB tests/native/codex_recovery_stand.py --codex "$codex_bin" --owner "$owner_bin"
   ```

   OpenCode:

   ```sh
   python3 -uB tests/native/launch.py --ro-bind "$owner_bin" --ro-bind "$PWD/crates/herder/src/store" -- \
     python3 -uB "$PWD/tests/native/opencode_recovery_stand.py" \
     --opencode "$opencode_bin" --core "$owner_bin" --schema-dir "$PWD/crates/herder/src/store"
   ```

   The first Codex run covers same-route 429, the second fallback and restart. `launch.py` creates a loopback-only network namespace and separate bubblewrap sandboxes for the fake HTTP model and the client. The OpenCode stand itself, inside the client sandbox, creates the project, owner profile, HTTP fixture and scenario records. Don't run the stand directly if you need CI-equivalent isolation. Both paths compare native IDs/receipts and protected chats. The fake provider spends no external quota.
3. For ChatGPT through bezbrowser use the existing fixture with a disposable Chrome:

   ```sh
   python3 -uB tests/native/browser_adapter_smoke.py --bin-dir "$bin_dir" --bezbrowser \
     --harness chatgpt --surface mcp --content text --iterations 1 --output "$output_dir/delivery"
   python3 -uB tests/native/browser_adapter_smoke.py --bin-dir "$bin_dir" --bezbrowser \
     --recovery success --output "$output_dir/recovery"
   ```

   In CI the scenarios `failed-retry`, `lost-receipt`, `lost-ack` and `stale` check the number of sends on a repeated failure, a lost answer and a new input. The scenario `zai-refusal` passes an unconfirmed pair of IDs and expects zero clicks. ChatGPT uses bezbrowser, Z.ai the extension; both stands start an isolated Chrome. For a live profile give a separate receipt of the installed process.
4. For a release take one verified SHA. Pass the prepared plan to `herder-recovery-rollout --plan <plan>`. Make sure that the plan picks the central owner and this SHA, holds the lease and keeps the previous selector for rollback. If an operation has already begun, work with its receipts. If the ACK was lost, match exactly that operation with the running process. If historical proof is missing, name the missing field and go on with the independent part of the work.
5. In the report say where the result can be reproduced. A release needs the installed SHA and a read through the regular consumer. For a live 429 wait for a natural event and compare the original turn, the one new turn, the previous chat and the route. Sending «Продолжай» by hand changes the chat and makes the observation worthless as proof.

The specifications are in the Agent Herder repository: `docs/system/recovery.md`, `docs/system/browser-extension.md` and `docs/system/releases.md`.

## Durable waits

Use `session_resolve` for the exact owner, then `wait_register` with that
`session_ref`, a stable `request_key`, `wake_message`, and `kind`. End the
turn after admission. Inspect `automation_get` before recovery. Never replace
an uncertain wake with a new timer. The [cutover guide](../../docs/resume-after.md)
covers sealed JSON inventories and rollback.
