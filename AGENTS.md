# Rules for every agent in this repository

One line per topic. Read the linked page before you do that kind of work. Whoever hands out work passes the rules on in the brief. Write agent texts in English; what the owner reads is in Russian.

## Before you start

- State: read [the current state](docs/AGENT-HERDER-CURRENT-STATE.md); check the installed version and saved results before you repeat a check. First isolated run from source: [dev-instance](docs/dev-instance.md). What herder can do: [overview](docs/overview.md).
- Continue existing work in its isolated checkout: first find its owner and saved results, then fix confirmed review findings there. No duplicates.
- Choose by gain to the owner: what they notice or asked for (`gain: owner` in the shared list), then what keeps herder working, tidying last. Set `gain` in `goal_set`. [Details](docs/agents/delivery.md#what-to-do-first)
- Use the shared goal tree as the only list of wishes. In the same turn use `goal_set` (topic `agent-herder`, `parent`), with the owner’s own words first in `text`, the date and source link if available, and `gain: owner`. Always set `due` when putting work off; also set `remind: true` when the owner put it off. Start agent proposals with «Предложение агента <name>». Put standing requirements in this file. [Details](docs/goal-tree.md#wishes)

## Strict rules

<!-- owner-rule:no-personal-phone-tests:2026-10-23:begin -->
- **Test calls go only through Matrix, between test bots in an isolated test room.** Never call or ring the real phone of the owner or anyone else for a test, demo or acceptance, by any route or fallback, at any hour. "Test it end to end" is no permission. If isolation is unknown, don't call. Before any work on calls or notifications read [test-calls](docs/agents/test-calls.md).
<!-- owner-rule:no-personal-phone-tests:2026-10-23:end -->
- **Fail open.** In doubt, in an unknown state or after a failure don't refuse by yourself: ask through `human_request` and go on once confirmed, or go on with a clear warning. Before data is lost for good, ask for specific consent. Fail closed only to protect secrets and access rights, and even there offer a clear regular way to confirm that doesn't bypass the rights check. A refusal nobody can confirm away needs its own reason in the PR. Don't repeat a send that may have happened: check its receipt.
- **Guard only your own effects.** Let harmless replays through or consult the component that owns the state. Keep and log fences for harmful repeats under an exact event identity, not a chat, person or payload. Preserve sign-in, permissions, and owner limits.
- **New code is Rust.** Exceptions: browser UI (`src/web-ui/`: TSX, HTML, CSS) and build or docs-check scripts outside `src/`. Never create or grow a `.ts` anywhere in `src/`, UI included. [Details](docs/agents/code-rules.md#architecture)
- **One failing harness never breaks another.** Lists and operations of the others go on; the answer names what is missing.
- **Harnesses are optional and independent.** Herder’s shared list, mail, workflows and pages must work with no harness or with any one harness; a missing or broken adapter does not take down the others.
- **New harnesses connect only as an external process through [AHAP](docs/external-adapter-protocol.md)**, never built in or around it. A method is missing: extend the protocol first. [Details](docs/agents/code-rules.md#architecture)
- **AHAP is the harness interface, MCP is its wire form.** Every public AHAP method and event must have a documented standard MCP form and pass the contract-generated mapping test. Keep non-MCP wire code only for a named, demonstrated gap; stdio and Streamable HTTP are transports, not different interfaces. [Mapping](docs/external-adapter-protocol.md#mcp-binding-and-migration-verdict)
<!-- owner-rule:functional-style:2026-12-10:begin -->
- **Functional core, imperative shell.** Pure functions decide (no I/O, clock, environment or randomness inside; time and settings are arguments), thin adapters at the edges do effects. A unit test without I/O for every pure function; as few integration tests as possible, each with its own unique temp folder. Code that breaks this is not merged. [Details](docs/agents/code-rules.md#functional-style)
<!-- owner-rule:functional-style:2026-12-10:end -->
<!-- owner-rule:file-size:2026-12-12:begin -->
- **File size:** aim for 400–600 lines, hard limit 800, tests included. Never grow a file past the limit, even one already over it: put new code in its own module. [Details](docs/agents/code-rules.md#file-size)
<!-- owner-rule:file-size:2026-12-12:end -->
<!-- owner-rule:ts-removal-with-port:2026-12-18:begin -->
- **A PR that ports TS to Rust deletes the replaced TS, its tests and every reference to them** in the same PR. [Details](docs/agents/code-rules.md#porting-ts-to-rust)
<!-- owner-rule:ts-removal-with-port:2026-12-18:end -->
- **At most three review rounds.** Fix findings in the same PR; approved and green: merge.
- **Don't get round restrictions.** Saw a violation: add an item to [ROADMAP.md](ROADMAP.md).

## Checking, merging, releasing

- Build and test with the ordinary command (`cargo test`, `go build`, `npm test`, `pytest`): on server-100 it takes its share of the machine itself, waits for room or sends you to GitHub Checks. Never go round it by a full path. Compile nothing on server-88 and 44. Flaky tests, binaries and live checks: [checking Rust](docs/agents/delivery.md#checking-rust).
- `main` is the integration branch and channel `dev`; `stable` is the `vX.Y.Z` tags. Short CI on a PR, full on `main` and at release: [release-channels](docs/release-channels.md).
- Every PR begins with whose request it is: the owner's words or the item (`topic/id`, who filed it), a link to the thread or session, and one line on what the user gets.
- The workflow `merge-green` merges finished PRs; keep an unfinished one a draft: a draft is only compiled with its unit tests, on one machine; marking it ready starts the checks. Checks wanted, merge not yet: ready with the label `hold`. Never close a PR as useless yourself: propose it with proof as an item in the topic `pr-second-look`, where Sonnet decides.
- Own ready PRs wait as PRs, not runner jobs, in repositories using standing `integration` CI; send early checks to the worker's own checkout. Setup and rollback: [project-ci](docs/project-ci.md).
- If you merge by hand, merge ready green PRs in a batch, after one joint `cargo check --lib --tests`; an urgent fix doesn't wait. [Details](docs/agents/delivery.md#merging-in-a-batch)
- Done means accepted live on the user's real path; PR, CI, artifact and deploy alone are not. Nobody accepts their own work on their word alone: the proof is something another can check. Only the owner's explicit exception allows skipping merge or deploy. Multi-step delivery: [workflow](docs/agents/delivery.md#multi-step-delivery).
- Add an MCP tool only if no existing one covers the need. Give deprecated things a removal date: a tool in `flat_rows_retired.rs`, other code by a comment `CI-MARK remove <id> size=S to=<replacement> by=YYYY-MM-DD -- what to delete and what replaces it`. A PR is red only when its own diff violates a mark; delete overdue code or record a reason.
- Do not accept your own work without an independent check against the goal and the facts. Done means accepted live on the user's real path; PR, CI, artifact and deploy alone are not. Nobody accepts their own work on their word alone: the proof is something another can check. Only the owner's explicit exception allows skipping merge or deploy. Multi-step delivery: [workflow](docs/agents/delivery.md#multi-step-delivery).
- Repeated wake-ups belong to the [workflow recipe](docs/cadence-scheduler.md). The old file is only for migration and rollback; never run two owners at once.

## Working beside other agents

- Before a herder or bezbrowser restart, a run on a Chrome profile or work with a phone: `resource_acquire`; afterwards `resource_lease_release`. It warns and never blocks. [Details](docs/agents/together.md#shared-resources)
- What can be undone (merge, rollout, restart) you do at once and silently; roll out yourself with `herder-rollout apply`. Write a letter only when something others use is broken (`important`) or your work stands still without the answer (`question`), with the whole context in it. Only the owner can forbid or order waiting. Ask them before deleting data, spending, changing keys or stopping a shared service.
- Scenario outcomes for reversible actions, irreversible actions and an explicit owner prohibition: [coordination decision checks](docs/agents/together.md#coordination-decision-checks).
- Waiting for somebody's work: `goal_set` with `follow: true` on its item, no polling. [Details](docs/agents/together.md#waiting-for-other-work)
