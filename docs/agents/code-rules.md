# Code rules

They hold for all agents and workers (Claude, Codex, OpenCode, ChatGPT). Put them in the brief of every worker.

## Architecture

- New code is Rust. Exceptions: the browser UI (`src/web-ui/`: TSX, HTML, CSS) and scripts for building and checking the docs outside `src/`. In all of `src/`, UI included, never create or grow a `.ts`: existing ones are only deleted or ported to Rust.
- A new harness connects only as an external process through [AHAP](../external-adapter-protocol.md). No built-in adapters and no way round the protocol. AHAP is herder's single complete interface for any adapter: every `HarnessAdapter` method (including `stopTurn`, `respondPermission`, `changeModel`, `listActiveSessions`, `renameSession`, `getPermissionState`) must be available through it. If a method is missing, extend the protocol first.

## Functional style

The owner's rule of 2026-12-10, for new code in all the project's repositories; in herder above all Rust (`crates/herder`).

1. Pure functions make the decisions (cancel, retry, route, fallback, parsing, error classification, state, choice of the next step): data in, a decision value out. No I/O, no reading of the clock or environment, no randomness inside. Time (`now_ms`), configuration and observations come as arguments.
2. Effects (processes, network, files, databases, browser, time, randomness, logs) live only at the edges in thin adapters: read, call the pure function, apply the result. An adapter has no branches of business logic.
3. Every pure function has a unit test without I/O: a table of inputs and expected results, without temp folders, network, processes, `sleep` or fake timers.
4. Integration tests with real processes, network or files are few, one per end-to-end path. Each uses its own unique temp folder (no shared paths), doesn't depend on order and doesn't use timeouts for synchronisation.
5. Changing old code with mixed logic: first move the decision into a pure function behind the same interface, fix the current behaviour with a test, then change it. One rule per change.
6. New code that breaks this rule is not merged. Details and the list of debts: [functional-core](../functional-core.md), [functional-refactor](../plans/functional-refactor.md).

## File size

The owner's rule of 2026-12-12, for all source code, tests included. Huge files cause conflicts between parallel PRs and are hard to read whole (example: `crates/herder/src/workflows.rs`, about 20 thousand lines).

1. Aim for 400–600 lines in a new file; the hard limit is 800. Never grow a file past the limit, even if it is already over it. Put new code in a separate module.
2. The CI check `scripts/arch-guard` blocks new and grown `.ts` in `src/`, new files longer than 800 lines, and growth of existing files beyond 800 lines.
3. Split large files in separate PRs without a change of behaviour: one file or one connected group per PR. First fix the behaviour with a test.
4. Exceptions: generated files, lock files, fixtures and data, plan documents and archived evidence in `.agents/`.

## Porting TS to Rust

The owner's rule of 2026-12-18: we are giving up TypeScript, and its CI checks must not hang on code that Rust has already replaced.

1. A PR that ports a module from TS to Rust deletes, in the same PR, the replaced `.ts`/`.tsx`, its tests and all references to them: entries in `.github/workflows/routing.yml` (vitest lists), `package.json`, `vite.config.ts`, deploy scripts.
2. Delete only what Rust really covers (check imports, workers loaded by a string, and `index.ts` re-exports). Leave the rest and name it in the PR description.
3. When no TS is left in `src/`, remove `tsc` and vitest from the fast CI level altogether. While there is TS, the fast level runs them only for a diff with `.ts/.tsx/.mjs` or `package*.json`.
