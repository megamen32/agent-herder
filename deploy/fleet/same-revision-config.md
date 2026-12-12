# Same-revision configuration transaction

`rollout-rust-http.py --same-revision-config --apply` changes the launch
configuration without changing the release. Both SHA arguments must name the
current release. The usual resource lease and main-ancestry guard remain in
force; the emergency override is refused.

Supply a fresh `--operation-id`, and CAS witnesses `--expected-config-sha256`,
`--expected-dropin-sha256`, `--expected-link-sha256`,
`--expected-binary-sha256`, and `--expected-invocation`. The link hash is the
SHA-256 of the exact symlink target bytes, without a newline. Supply `--port`,
`--public-origin`, `--auth-config`, `--web-root`, and each
`--trusted-owner-profile` explicitly. The operation fails closed if an existing
operation ID is reused.

To restore, use the same operation ID with `--same-revision-config
--restore-config --apply`, and supply fresh CAS witnesses for the currently
running generation and the completed transaction's after-state. The original
config, drop-in and link target are restored byte-for-byte. Receipts and
snapshots are stored under `rollback/config-<operation-id>`; retain this
directory until restoration is no longer needed. A failed restart triggers a
guarded restoration and checks the new restored generation and MCP readiness;
if external changes prevent safe restoration, the command reports failure
instead of overwriting them.
Cleanup renews its lease and rechecks the witnessed service generation before
each restoration step and restart. If either guard fails, cleanup stops and
writes `cleanup-receipt.json` with the observed hashes and generation; the
original configuration may require a later, separately guarded recovery.
