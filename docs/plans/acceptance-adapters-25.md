# Adapter 25: isolated daemon and offline acceptance, server-100

**Passed: live isolated OpenCode handoff.** Merged `origin/main` at `8e25302b`. Fresh synthetic state per profile below `/home/roomhacker/work/accept-adapters25/tmp`; independent ephemeral loopback ports for the daemon and the simulated native v2 server. No deployed profile, system service, live account, or launcher checkout used.

`live_handoff` starts the built `herder-http --isolated-adapter-profile PROFILE.json` with a cleared environment, private home and lease directory. One daemon, one native fixture and one session remain alive across three generations. Only the separate stdio AHAP processes change. The isolated endpoint uses a per-run bearer token. No native session creation endpoint exists in the fixture.

* **Passed:** TS default → Rust → TS, same host, harness, `ses_25`, one journal alias. The test pauses Rust startup at `/openapi.json`, waits for a concurrent send to enter the daemon mailbox, then releases startup. Exactly one native POST with `input-25` is admitted in generation 2.
* **Passed:** Rust returns `msg_0` once. After rollback, retrying that input returns the identical receipt, no POST and no repeated event. A new TS send in generation 3 emits `msg_1`. Final state: two distinct inputs, two native POSTs, two receipts, cursor 2. Graceful shutdown waits for the daemon and checks its journal.
* **Passed:** owner selection rejects stale generations, unknown sessions, pending outcomes and draining owners. ACP exact lookup via `session/list` passed against a simulated child. Duplicate IDs and incomplete pages fail closed; no `session/load` side effects.
* **Not verified:** push subscription transfer, more than 200 messages between polls, crash between journal commit and HTTP response, live providers, standard MCP/autopilot/recovery and production routing. Events here are native message-history deltas, not lifecycle notifications. The TS OpenCode runner has no push subscription. The isolated daemon supports OpenCode only.

| Profile | TS → Rust → TS | Evidence and limitations |
|---|---|---|
| OpenCode | Passed live | Reads, write during handoff, retry, event deduplication and post-rollback write as above. |
| Codex | Passed for exact reads | TS session index and Rust native app-server fixture; same UUID, host and harness. Initial group-exit check caught a child still present. Closing stdin before verifying group exit fixed the run. |
| Claude CLI | Passed for exact reads | TS SDK file reader and Rust CLI reader, one JSONL transcript, stubbed version probe. Same UUID; lastActivity differs (file time vs message time). |
| Claude Web | Not verified | Isolated Rust `getSession` returned Remote without credentials. Live API excluded. |
| ZCode | Not verified | Rust Observer in a separate process read `task` from synthetic SQLite. No TS server paired. |
| ACP | Not verified as a pair | Rust `getSession` passed for `acp:test:a` with list capability. |
| ChatGPT | Not applicable | TS excludes `bezbrowser` by design. Separate Rust fake MCP test covers tab identity, not ownership transfer. |
| Z.ai | Not applicable | TS excludes `bezbrowser` by design. |
| Qoder | Not verified | Rust AHAP read `qs_test` from isolated JSONL. |
| Hermes | Not verified | Rust AHAP read `agent:a` via loopback gateway fixture. |
| MiniMax Code | Not verified | Rust AHAP read `live` and continuation via loopback controller. |

No dedicated TS stdio runners found for ACP, Qoder, Hermes or MiniMax in this checkout. No substitute runner counted as TS. The matrix prints individual failures; its process exit alone is not acceptance.

## Reproduction

> 18.12: TS-раннеры codex/claude/opencode удалены (#662), поэтому ignored-тесты `codex_roundtrip`, `claude_roundtrip`, `opencode_roundtrip` и `adapter_handoff` удалены; описанный ниже прогон исторический.

From the isolated checkout run `npm ci --ignore-scripts`, `npm run build:core`, `node_modules/.bin/tsc`. Set a private `TMPDIR` and `umask 077`. Build with `cargo build --locked --manifest-path crates/herder/Cargo.toml --bin herder_adapter_profile --bin herder_ahap_opencode --bin codex_ahap --bin herder_claude_ahap --bin herder_qoder_ahap --bin herder_hermes_ahap --bin herder_acp_ahap --bin herder_ahap_minimax --example adapter_fixture --example adapter_matrix`.

```sh
B=$PWD/crates/herder/target/debug
export TEST_HOST=$(hostname) NODE_BINARY=$(command -v node)
export OPENCODE_AHAP_BINARY=$B/herder_ahap_opencode CLAUDE_AHAP_BINARY=$B/herder_claude_ahap
export CODEX_AHAP_BINARY=$B/codex_ahap CODEX_FIXTURE=$B/examples/adapter_fixture
cargo test --locked --manifest-path crates/herder/Cargo.toml --bin herder_adapter_profile -- --include-ignored --nocapture
cargo test --locked --manifest-path crates/herder-http/Cargo.toml --test adapter_handoff -- --ignored --nocapture
"$B/examples/adapter_matrix"
```

`herder_adapter_profile PROFILE.json` accepts a trusted offline profile with `host`, canonical `instance`, `harness`, absolute pre-created private `state`, `session`, `ts` and `rust` registry entries, and optional `adapter_backend` (`ts` or `rust`; when omitted the default is `Backend::default_for(harness)`: Rust for codex, claude, opencode, minimax-code, fast-agent, acp, zcode, hermes and qoder; TS for chatgpt and zai). Keep the same state, host and instance on rollback. One invocation reads one session and exits. A failed initialization or unconfirmed process exit can leave the journal closed; reconcile before retry, never delete the lease to force a switch.

The offline reader is independent of the live test. For the daemon use the same schema with OpenCode entries and a new private state directory. POST JSON to `/profile` with `op` set to `read`, `switch` (with `adapter_backend`), `send` (with stable `input` and `message`), `events` or `stop`. Use the address and bearer token returned on startup. A switch is scoped to the running daemon; startup selects the configured backend. Unknown outcomes block handoff. No production rollout was performed.
