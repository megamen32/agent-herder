# Session search — 2026-12-10

## Goal and scope

Improve the existing Rust transcript search, using one canonical SQLite message corpus with Unicode FTS5 and a trigram companion. Expose read-only flat MCP tools `session_search` and `session_last_assistant`; preserve existing tool response contracts. Incremental updates only; no native history fetch during the new queries.

Owner clarified that a separate search system/sidecar is unwanted. Both new tools and the existing search must use the same indexed message rows.

Branch: `feat/session-search`
Base: `42a2367f89d419b61ec6632eb9f8913ac0574b5f` (`origin/main`)
Worktree: `/tmp/opencode/herder-session-search-20261210` on server-100.

No merge or deployment is authorized. Do not edit the dirty primary checkout.

## Status

- Architecture: explicit v4→v5 fenced migration of the existing authority store; one canonical content table, two FTS tokenizers; legacy snapshots remain explicitly non-message data until normalized observations arrive.
- Implementation: complete. Existing global AND/OR/NOT and group semantics are evaluated over session sets; phrase/proximity leaves remain message-local. Final source is ready for validation.
- Verification: RED recorded for catalog, migration, message indexing and dated-search compatibility. Focused catalog/search/migration checks passed. First full `cargo test --locked --manifest-path crates/herder/Cargo.toml -- --test-threads=4` stopped at two pre-existing `NativeTurn.failure` fixture omissions in `canonical_waits.rs`; both fixtures were verified identical to HEAD and corrected with `failure: None`. Final full test, clippy, private migration/bootstrap and real stdio MCP smoke remain.
- PR: pending completed verification.

## Decisions

- Defaults: limit 5, around 1. Bounds: limit 1–20, around 0–3. Snippets and each context excerpt are bounded to roughly 400 Unicode characters.
- Completion is determined from explicit native evidence. Missing provider finish timestamps remain null; intermediate/tool/reasoning messages never qualify as a final answer.
- Partial page numbering uses stable native identities and overlap; full snapshots can correct ordinal metadata without rewriting unchanged FTS text.
- New query paths never refresh from the provider. Empty/unavailable state is reported with structured errors.

## Review corrections

- Preserved explicit boolean session semantics with a bounded pure AST and session-set CTEs; standalone core suite is green (16 tests), including comparison against the old session-document FTS behavior.
- Runtime checks found the existing session binding resolver only accepted schemas 2–4. It now also accepts validated v5 and still checks the writer version; authorization checks are unchanged.
- Pure observation checks passed 7/7 and the native timestamp/UTC date compatibility regression passed. The first scoped runtime run recorded the resolver failure before its fix; final rebuilt Cargo tests will verify the correction.

## Acceptance and final-check update — 2026-12-10

- Isolated native stdio MCP smoke PASS (25 requests, 200 synthetic messages, RU/EN/snake_case/trigram substring, bounded snippets/context, errors and defaults, last completed answer excludes later intermediate messages, legacy session_messages/session_status intact). Provider RPC delta = 0 for index-only reads. See /tmp/opencode/herder-session-search-dev-20261210/logs/stdio-smoke-4.json.
- Isolated migration CLI and owner bootstrap acceptance PASS (v4→v5, repeat no-op and wrong owner fence). See migration-acceptance.json in the same log directory.
- Full suite compiled, but the library run stalled >48 minutes; 19 adapter tests initially failed. All 19 passed on individual reruns against the same compiled test binary; the browser draft cross-process test also passed twice independently. All reported search and v5 migration tests passed. Original task-owned process group was stopped; no unrelated process was stopped. Full test is not yet certified; completion retry test and complete rerun remain, as does clippy. The server root filesystem was 99% full.
- The branch is being preserved as a coherent source commit before final verification; no merge or deployment.

## Follow-up validation

- Published feature commit 03c1e86da834907f61331093bf2f5c2bb85fbb65 to origin/feat/session-search; remote SHA verified. Root-owned reflogs on the task worktree prevent normal local HEAD updates; preserve exact commits under refs/herder-task-preserve/session-search-20261210, without changing shared Git permissions.
- Full library rerun: 891 passed, 0 failed, 17 ignored. All earlier transient failures, including both long-running tests, also passed independently. The integration suite stopped at browser_registration attachment conflict expectation (line 636). The unchanged mcp_create.rs:718–720 contract directly rejects a changed replay with idempotency_conflict/effect none/retry forbidden, not a task ID. Updated only that test expectation, retaining its exact replay and native call count assertions.
- Clippy reported one redundant binding introduced by the feature and three pre-existing collapsible-if lints in workflows.rs (unchanged between base and observed origin/main). Removed the redundant binding and collapsed the three equivalent conditions without changing workflow semantics. Re-run clippy and full tests on the follow-up revision.
