# Versioned RAG embedding migration

The new collection `agent_herder_sessions_v1_qwen1024_v1` uses
`qwen3-embedding-fast-1024-v1` (1024 dimensions). Do not copy, truncate,
or relabel old vectors. The versioned state is the configured legacy
state path plus `.qwen1024-v1`. If absent, only legacy opt-in options are
inherited; old checkpoints and run state are never reused.

Indexing is opt-in and requires a private operator-maintained manifest
at `AGENT_HERDER_RAG_SCOPE_FILE`. Every allowed source is an independently
verified exact session/file identity and expected absolute project directory.
The format is literal tab-separated records, for example (synthetic values):

    deny    /synthetic/restricted-project
    allow   codex   /synthetic/authorized.jsonl   /synthetic/approved-project
    allow   opencode   approved-session-id   /synthetic/approved-project

Replace the displayed separators with tabs. Populate all operator exclusions
as denied roots; never derive the allowlist by scanning unknown transcripts.
An absent/invalid manifest, unknown source, excluded project or mismatched
project fails closed. The CLI checks scope and opt-in before opening data,
then checks the source project before reading messages; VectorIndex checks
scope again before writing. Treat the manifest as trusted configuration,
not request data. Keep it outside the public source tree and use verified
source paths/IDs, not untrusted symlinks or aliases.

Deploy only after the exact Qwen alias returns verified 1024-dimensional
vectors, scoped indexer tests pass and the owner independently verifies
the permitted sources. Rebuild only those sources. Preserve the legacy
collection and state for rollback. Never activate a full historical reindex
from inherited opt-in alone.
