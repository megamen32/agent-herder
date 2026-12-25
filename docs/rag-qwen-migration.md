# Versioned RAG embedding migration

The new collection `agent_herder_sessions_v1_qwen1024_v1` uses
`qwen3-embedding-fast-1024-v1` (1024 dimensions). Never copy, truncate or
relabel old vectors. The versioned state is the configured legacy state path
plus `.qwen1024-v1`. If absent, only legacy opt-in options are inherited;
legacy checkpoints and run state are never reused or modified.

## Required authority and explicit source scope

Do not enable historical reindex from inherited opt-in alone. The operator
must independently verify each permitted source and all excluded roots for
that host, then provision a private JSON manifest at
`AGENT_HERDER_RAG_SCOPE_FILE`. It must be an owner-only file in an owner-only
canonical directory, under ancestors that other users cannot replace. Old
TSV manifests are intentionally invalid. There is no implicit source discovery
or broad enrollment. Example format (synthetic placeholders, not runnable):

```json
{
  "version": 2,
  "denied_roots": ["/synthetic/restricted-project"],
  "allowed": [{
    "harness": "codex",
    "source": "/synthetic/profile-home/sessions/authorized.jsonl",
    "project": "/synthetic/approved-project",
    "owner_profile": "/synthetic/private/profile.json",
    "principal": "fixture-owner",
    "address": {
      "instance": {"node":"fixture-node","instance_id":"fixture-instance"},
      "native_session_id":"fixture-native-id"
    },
    "session_ref": "fixture-registered-ref",
    "file": "/synthetic/profile-home/sessions/authorized.jsonl",
    "device": 1,
    "inode": 2
  }]
}
```

The manifest is not a grant. The existing protected owner launcher must validate
its current authority, and its read-only registry must prove the exact owning
principal, node, instance, harness, registered session and native ID. The
operator must independently prevalidate the complete set of canonical, lexical
exclusion roots and aliases before provisioning the private manifest. If that
cannot be established without prohibited access, do not provision it. The CLI
never probes denied roots and rejects lexical matches before touching the
candidate's source, project or profile paths. Allowed paths reject symlink
components rather than resolving them. For rollout sources, the protected profile's native thread
metadata must bind the native ID to exactly this rollout path/project; the
pinned, no-follow file's first header must also match both before any message
is read. For SQLite readers, `source` is the exact native session ID and `file`
is the documented database under the protected profile's home; ambient
`HOME` or database environment overrides never identify the source. The pinned
file must match device/inode and project metadata and messages are read in one
read-only snapshot. An unknown binding, missing metadata, symlink, file swap,
unapproved owner/session or source change is a refusal, not an invitation to
scan for an alternative. No new grants are created.

The runtime receives an opaque permit and rechecks the owner, source,
manifest and opt-in during indexing. Point IDs include the full scoped owner
and source identity, not merely a native session ID; semantic lookup also
filters on the same owner scope. Project roots are not inferred from names or
untrusted aliases. Provisioning a correct manifest is an operator task using
already authorized metadata, not transcript discovery.

## Model and mutation receipts

Use only the shared canonical HTTPS embedding endpoint (loopback HTTP is for
synthetic fixtures). The gateway's label alone is insufficient if it rewrites
upstream identities. Do not deploy/reindex until the guarded gateway has
verified the exact raw upstream model and actual 1024-dimensional Qwen vectors.
The client validates the returned canonical model, exact row count, unique
explicit indices, finite values and 1024 dimensions; every batch is validated
before any vector-store mutation. Missing/mismatched model or row identity
fails closed. Store model/dimensions, owner/source scope and deterministic
source fingerprint with each point.

This CLI is a one-shot, empty-source migration, not a destructive reindexer.
It checks exact empty-source count, reserves a private durable attempt marker
under `rag-qwen1024-v1.receipts` beside the protected owner profile, and requires
explicit completed Qdrant upsert receipts plus exact total/provenance point
counts before reporting success. The marker is independent of manifest name and authority generation;
both pending and completed attempts block replay and replacement. If any
mutation is unconfirmed or counts are inconsistent, the attempt remains
pending and requires a separately authorized read-only reconciliation. Do not
remove its receipt or delete stale points to force a retry. There is no safe
replacement/reconciliation command in this PR. Keep the legacy collection and
state for rollback, and do not activate a broad migration or overwrite already
indexed sources. Operators must verify source eligibility and exact gateway
provenance before deployment; real migration is not proven by a mock.

## Synthetic preflight

Run only the loopback fixtures, which provision a newly registered synthetic
owner and native source in temporary private directories without production
credentials, Qwen, or existing transcripts:

```sh
cargo test --locked --manifest-path crates/herder/Cargo.toml --test rag_qdrant_auth --test rag_qwen_migration
```

The fixture checks the protected owner/session and native metadata gate,
header/symlink/exclusion refusal, exact SQLite source snapshot, returned model
and row identity, completion and count receipts, replay refusal, and untouched
legacy state. The prior live canary switch is not valid for the new collection.
The separate canary requires explicitly provisioned synthetic owner scope and
payload, `HERDER_QDRANT_QWEN1024_CANARY=1`,
`HERDER_QDRANT_CANARY_COLLECTION=agent_herder_sessions_v1_qwen1024_v1`, and the
new session ID `herder-qdrant-gateway-canary-qwen1024-v1`. Do not run any live
canary merely because mocked CLI fixtures pass.
