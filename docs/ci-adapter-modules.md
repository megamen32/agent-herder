# Adapter module CI: observed test ownership and conservative next gate

Agent Herder currently builds on Linux first. The existing
`scripts/affected-crates.py` selects changed crates and their reverse
path-dependency closure; for a change inside `crates/herder`, the crate itself,
`herder-http` and `herder-compat` are actual dependents. It cannot infer individual
adapters because they are Rust modules, not independent Cargo crates. Keep
the existing protected Browser fixture and ChatGPT recovery check, the
root crate/all-target compile check, and required native authorization/contract
fixtures. Nothing in this inventory changes that policy.

## Actual module/test seams

| Adapter family | Actual leaf paths and tests | Safe current interpretation |
| --- | --- | --- |
| Fast Agent | `adapters/fast_agent/`, `fast_agent_port/`, `herder_fast_agent_ahap.rs`; library filter `adapters::fast_agent_port`, integration `fast_agent_ahap` | Candidate for focused hermetic tests: real existing fake CLI checks create/send/read/ownership and failures, not an actual provider call. `other_adapters_fast_agent` is ignored and needs an installed CLI, so it is not counted as routine proof. |
| MiniMax Code | `adapters/minimax_code/`, `herder_ahap_minimax.rs`; library filter `adapters::minimax_code`, integration `other_adapters_minimax` | Candidate for focused native read/lease/identity parity. The active integration test exercises selected store and restart. |
| Qoder / Claude / Codex | `qoder/`, `qoder_port/`, `claude/`, `codex/`; `qoder_ahap`, `other_adapters_qoder` | Keep current full impacted suite. Claude native projection calls `QoderReader::message`; Claude serves through `qoder_port::serve_claude`; Codex CLI uses `qoder_port::runtime::run`. Qoder-only selection would miss real consumers. Named tests are useful but not the complete closure. |
| OpenCode | `ahap_opencode/`, `opencode/`, `ahap_opencode.rs`; existing lifecycle, identity, delivery, V1 API integration targets | Keep full impacted suite. Module also contains ChatGPT callbacks, continuation/recovery and shared session semantics. |
| ZCode | `adapters/zcode/`; existing `zcode_ahap`, `zcode_create_stdio`, `zcode_ts_parity`, `zcode_owner_first_message`, `zcode_app_server_protocol` | Keep full impacted suite. Queue/approval, native receipt and shared owner routes do not form an isolated provider leaf. |

Common boundaries such as `adapters/ahap_contract*`, `ahap_dispatch/`,
`owner_extra_harnesses/ports.rs`, `application/scoped_stop`, manifests and any
unmapped source stay full. The shared connector tests are not a phantom
`connector_contract` binary: they are the existing named ignored tests included
by `launcher_scoped_profile` (see `fleet-session.yml` for their precise
`--ignored --exact` invocation and the existing herder-compat binary).
Any selected adapter still needs common authorization/identity/readback
checks and the dependent crate checks from the current dependency closure.

## One executable shadow plan

```sh
git diff --name-only --no-renames -z origin/main...HEAD | python3 scripts/adapter-test-plan.py
```

The plan identifies exact existing source prefixes, library test filters and
integration targets. Mixed/unknown source and shared contract changes report
`mode=full`. Only Fast Agent and MiniMax leaf-only changes are currently
`shadow-focus` candidates. Both still compile the Herder crate/affected
dependents, and the script **does not gate CI or suppress any test**.
Its unit tests check every integration target exists and the shared contract
test names match the current live workflow. An actual hosted compile/test
run of this map has not been performed.

First integration step: make the existing Linux crate selection emit the
adapter plan alongside its normal result, and compare the candidate target
list and test outcomes against the ordinary full impacted suite on actual
leaf changes. Ensure direct Fast Agent and MiniMax integration targets are
run when their leaf changes, rather than relying on broad library tests
alone. Only after hosted parity, exact shared interface/consumer coverage and
failure/refusal evidence should the fast tier stop running unrelated module
tests. Unknown/shared changes, `full-ci`, scheduled/manual and release
continue full. No per-provider OS matrix, extra CI workflow, or second
source of account/permission policy.
