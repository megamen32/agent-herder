# Project release coordination

The Rust compatibility bridge is sealed over the canonical resource owner; it is not a second ownership authority. This is the module's contract: `crates/herder/src/application/project_release_bridge.rs:1`.

## Values accepted by the bridge

- Lease TTL defaults to 300 seconds and is accepted only in the inclusive range 30..=1800: `crates/herder/src/application/project_release_bridge/types.rs:89-96`.
- Release tokens must be exactly 64 hexadecimal characters: `crates/herder/src/application/project_release_bridge/helpers.rs:25-31`.
- Public claim output contains resourceRef, claimId, principalRef, sessionRef, acquiredAt and expiresAt: `crates/herder/src/application/project_release_bridge/helpers.rs:1-8`.
- Remaining time is computed from the stored expiry and saturates at zero: `crates/herder/src/application/project_release_bridge/helpers.rs:9-16`.

The bridge's Rust source and tests are the authority for this contract. This document does not describe retired Python rollout tools, server-side builds, paired TypeScript proof, recovery commands, or browser-selector binding workflows.
