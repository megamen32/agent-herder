# Adapter 25: isolated offline acceptance, server-100, 2026-12-13

**Partial, not ready for a service cutover.** Base `a823feef`. No deployed profile, system service, live account, or launcher checkout used. Fresh synthetic state per profile below `/home/roomhacker/work/accept-adapters25/tmp`; loopback listeners requested port zero. Each generation launches a separate stdio AHAP process. Restarts below are adapter restarts, not daemon restarts.

| Profile | TS → Rust → TS | Evidence and limitations |
|---|---|---|
| OpenCode | Passed for exact reads | Both real runners against a local v2 HTTP fixture. Same host, harness, `ses_25`, one journal alias across generations 1–3. |
| Codex | Passed for exact reads | TS session index and Rust native app-server fixture; same UUID, host and harness. Initial group-exit check caught a child still present. Closing stdin before verifying group exit fixed the run. |
| Claude CLI | Passed for exact reads | TS SDK file reader and Rust CLI reader, one JSONL transcript, stubbed version probe. Same UUID; lastActivity differs (file time vs message time). |
| Claude Web | Not verified | Isolated Rust `getSession` returned Remote without credentials. Live API excluded. |
| ZCode | Not verified | Rust Observer in a separate process read `task` from synthetic SQLite. No TS server paired. |
| ACP | Failed admission | Simulated ACP peer initialized. Rust advertises list, not `getSession`; rejected before read. |
| ChatGPT | Failed at TS startup | TS browser runner rejects `bezbrowser`. Separate Rust fake MCP test covers tab identity, not ownership transfer. |
| Z.ai | Failed at TS startup | Same transport rejection; no simulated end-to-end session. |
| Qoder | Not verified | Rust AHAP read `qs_test` from isolated JSONL. |
| Hermes | Not verified | Rust AHAP read `agent:a` via loopback gateway fixture. |
| MiniMax Code | Not verified | Rust AHAP read `live` and continuation via loopback controller. |

No dedicated TS stdio runners found for ACP, Qoder, Hermes or MiniMax in this checkout. No substitute runner counted as TS. The matrix prints individual failures; its process exit alone is not acceptance.

## Reproduction

From the isolated checkout run `npm ci --ignore-scripts`, `npm run build:core`, `node_modules/.bin/tsc`. Set a private `TMPDIR` and `umask 077`. Build with `cargo build --locked --manifest-path crates/herder/Cargo.toml --bin herder_adapter_profile --bin herder_ahap_opencode --bin codex_ahap --bin herder_claude_ahap --bin herder_qoder_ahap --bin herder_hermes_ahap --bin herder_acp_ahap --bin herder_ahap_minimax --example adapter_fixture --example adapter_matrix`.

```sh
B=$PWD/crates/herder/target/debug
export TEST_HOST=$(hostname) NODE_BINARY=$(command -v node)
export OPENCODE_AHAP_BINARY=$B/herder_ahap_opencode CLAUDE_AHAP_BINARY=$B/herder_claude_ahap
export CODEX_AHAP_BINARY=$B/codex_ahap CODEX_FIXTURE=$B/examples/adapter_fixture
cargo test --locked --manifest-path crates/herder/Cargo.toml --bin herder_adapter_profile -- --include-ignored --nocapture
"$B/examples/adapter_matrix"
```

`herder_adapter_profile PROFILE.json` accepts a trusted offline profile with `host`, canonical `instance`, `harness`, absolute pre-created private `state`, `session`, `ts` and `rust` registry entries, and optional `adapter_backend` (`ts` by default). Keep the same state, host and instance on rollback. One invocation reads one session and exits. A failed initialization or unconfirmed process exit can leave the journal closed; reconcile before retry, never delete the lease to force a switch.

This tool does not route daemon traffic. One alias is not proof of one native write or one event stream. No write, subscription, recovery, autopilot, MCP, direct native entry point or browser tab release accepted. No claim of production exclusivity. Keep service cutover blocked until those paths share the fence and the missing paired runs pass.
