# ZCode recovery in the Rust adapter

## Admission recovery

The Rust adapter recovers admission evidence rather than assuming that a lost
response means an operation failed. In
[recovery.rs](../crates/herder/src/adapters/zcode/recovery.rs),
`read_messages` reads messages after a lost send acknowledgement and runner EOF,
then calls `getSession` to verify the native session ID and harness. A mismatch
returns an error. This is session identity verification, not process identity
verification or automatic same-SID continuation after a workspace crash.

## Verification

The following integration tests in
[zcode_create_recovery.rs](../crates/herder/tests/zcode_create_recovery.rs)
exercise the real Rust AHAP runner against a fake native server:

- `a_create_cut_by_a_killed_runner_does_not_block_the_next_runner`:
  a new create succeeds, the lost create is not repeated, and its journal
  receipt becomes `create-unknown`.
- `a_message_cut_by_a_killed_runner_still_waits_for_its_admission`:
  an unresolved send remains pending; a new create returns `notSubmitted`
  and no native create is issued.

The helper `die_while_sending` simulates a failed fenced write using
`Store::send` and an injected I/O error. These tests do not send SIGKILL
to a real process or exercise a production provider.

## Limits of the verified recovery contract

The former hook-primary lifecycle, workspace process identity tracking,
descendant accumulation, systemd invocation death proof, and automatic
same-SID continuation after workspace or Herder-parent SIGKILL are not
established by these Rust recovery paths or tests. In particular, the former
`activeNativeOwner`, `getWorkspaceRuntimeIdentity` and
`ZCODE_AGENT_RUNTIME_UNAVAILABLE` identifiers were not found in the Rust
source or ZCode integration tests during this audit.

Do not infer business completion, safe prompt replay, or production crash
acceptance from admission recovery. A real crash acceptance would require
separate evidence from an isolated session.
