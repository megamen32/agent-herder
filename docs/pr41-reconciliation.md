# PR 41 recovery decisions

Baseline: `origin/main` at `03ff6957fd262432f71f3eb9fae8178add87b5d6`.
Exact original worktree files and all index stages are preserved on
`archive/pr41-session-transcript-exact` (`e606df8051a0610860157215ee5cc8caaeeb6604`).
The TypeScript candidate `recovery/pr41-session-transcript` is not a release
candidate: it overlaps active browser work and is not the Rust owner path.

## Decisions

| Original behavior | Rust/main result |
| --- | --- |
| Parse Herder and Codex session links | Missing: repaired in this branch for authorized reads and export. Each resolved native ID is rechecked against the principal, owner instance and session grant. Explicit harness and host constraints are retained. |
| Exact identity and ambiguity | Existing registry lookup rejects duplicate native identities; multi-owner read routing rejects multiple authorized matches. It never adopts a discovered session as authorization. |
| Codex target outside the Herder working directory | Existing Rust export reads the authorized owner's native rollout under its own storage and archives under the owner workspace; the native session's project directory need not be the archive directory. |
| Codex storage escape protection | Existing rollout reader confines reads to `sessions` or `archived_sessions`, rejects symlinks with `O_NOFOLLOW`, checks the session metadata identity and refuses a changed snapshot. |
| Full native transcript export and bounded response | Existing Rust export preserves native bytes and a manifest, returns a bounded digest, and only inlines within its size cap. This is not equivalent to the old raw/messages offset API. |
| Message and inventory pagination | Authorized search and registered listings use snapshot-bound cursors; changing the visible snapshot rejects continuation. Ordinary message cursors remain unsupported and native message cursors must not be passed through as snapshot-safe. |
| Search by session title, ID or CWD with offset | Authorized metadata substring matches are combined with transcript FTS results; a cursor binds continuation to the caller, scope, visible metadata and indexed revisions. |
| Remote export | Rust multi-owner export selects exactly one authorized registered owner or reports ambiguity. A file handle belongs to that owner; it is not a local file on another host. |
| Server 100 alias and portable fleet test | Present on main in `coordination/notes.rs` and `tests/harness-mesh-fleet-direct.test.ts`. |
| Conflict stage 3 scheduled delivery | Main retains the shared registration deadline and the corresponding tests. |
| Uncommitted ChatGPT export | The corresponding commit `4efa51de` is an ancestor of main; later main changes extend it. Excluded active browser work was not modified here. |
| Uncommitted HTTP keepalive and release guidance | Main has the keepalive/header/request timeout values; release guidance is byte-identical to the staged file. |
| Plan evidence and all conflict-stage bytes | Preserved verbatim on the archive branch; not runtime behavior. |

## Scope and evidence

The changed Rust files are the owner read resolver, Codex owner composition,
multi-owner read router and tests only. No ChatGPT command or callback code is
changed. `session_link` library regressions exercise allowed links, wrong host,
wrong harness and wrong principal. The isolated fake-Codex stdio consumer
creates its own authority and native process, reads via a Herder URL, exports
via a Codex URL and checks the resulting file. It verifies wrong-host refusal,
explicit rejection of an unsupported cursor, and refusal to export a symlinked
rollout. A two-owner stdio test verifies ambiguous native IDs are not selected.
The storage regression tests a valid rollout, an outside path, a symlink and
wrong embedded identity. `cargo check --bins` passes with the isolated target.

This branch addresses link lookup, metadata search and search/list pagination;
native message pagination remains a separate limitation. It must go through the project's Workflow and an
isolated dev-instance check before merge/deploy. No production service was
changed as part of this recovery.
