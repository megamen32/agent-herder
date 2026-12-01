# Functional core, imperative shell

Put new TypeScript decisions in plain functions under `src/core/<area>/<rule>.ts`.
Name the file for the decision it owns. Put its table tests in a sibling
`<rule>.test.ts`. A caller should be able to exercise a rule with a few values
and an expected result, without a running adapter, filesystem, or fake timer.

Use readonly inputs and return a value describing the decision. Keep classes,
module-level mutable state, input mutation and implicit I/O out of the core.
Pass in the current instant, sampled randomness, configuration and observations
as data. Use explicit units such as `nowMs`. Keep native parsing contracts
(including existing date interpretation) at the boundary when they depend on
the environment.

The shell reads the clock, environment, files or network, calls the rule and
applies the result. Keep locks, revision checks, writes and error handling
with their current owner. When changing a legacy class method with decision
logic, first extract the decision behind its unchanged public interface.
Characterize the existing path, then rerun it against the delegated path.
Prefer one rule per change. Leave unrelated methods for their next change.

## Pilot

`UnfinishedSessionStore.deferQuotaRecoveryProbe` decides when an exhausted
candidate should be probed again. The store parses the reset timestamp and
supplies the candidate flag, attempt count and clock value to `nextQuotaProbeMs`.
The core returns an epoch timestamp. The store serializes it and writes under
the same revision check. The shared backoff rule lives beside the decision.

## Proposed guard

Scope an ESLint override to production files in `src/core/**`. Restrict imports
of Node I/O, adapter and shell modules. Use restricted globals/selectors for
fetch, process.env, Date.now(), zero-argument new Date(), Math.random(), class
definitions and mutable module bindings. Permit type-only imports and keep
Vitest setup in test files. Lint cannot prove imported helpers pure. Review
transitive dependencies and validate with direct input/output tests before
enabling the guard.

## Ranked migration backlog

Locations refer to base `d056a43a`. H counts file appearances from
`git log --since=60.days --name-only --format= -- src` on 29 November 2026.
G estimates the fixture the test can shed (1 small filter, 2 clock or state,
3 store, adapter or route). R estimates extraction safety (3 isolated mapping,
2 coupled decisions, 1 lifecycle-sensitive). Rank by G × H × R. File heat
measures changes anywhere in the file. It is a proxy for changes to the rule.

| Rank | Source under src/ at base | Pure rule and first test | G × H × R |
|---:|---|---|---:|
| 1 | autopilot/unfinished-session-launcher.ts 1844–1865, 710–712 | nextQuotaProbeMs and quotaBackoffMs. A skipped candidate with a distant reset makes the next candidate due immediately. Pilot. | 3 × 182 × 3 = 1638 |
| 2 | web/server.ts 2254–2261 | journalQueryArgs. Cap 2001 lines at 2000 and omit an invalid since value. | 3 × 155 × 3 = 1395 |
| 3 | autopilot/unfinished-session-launcher.ts 6199–6206 | quotaRetryDeadline. Convert a future reset in seconds to milliseconds. An elapsed reset uses the sampler interval from the fallback clock read. | 2 × 182 × 3 = 1092 |
| 4 | web/server.ts 287–294 | scheduledTaskFlags. A paused cadence has no actions and cannot be overdue even after its deadline. | 3 × 155 × 2 = 930 |
| 5 | adapters/codex-app-server.ts 1875–1894 | classifyTurnOutcome. A completed turn with questions needs input. Preserve the distinct unknown-status and in-progress cases. | 3 × 95 × 3 = 855 |
| 6 | adapters/zcode.ts 1492–1495 | officialMeshAdmission. A selected socket whose snapshot expires exactly now cannot admit. | 2 × 115 × 3 = 690 |
| 7 | adapters/codex-app-server.ts 424–432 | nextObservationPoll. A sixth consecutive failure waits 30 seconds. Success resets the failure count. | 2 × 95 × 3 = 570 |
| 8 | autopilot/unfinished-session-launcher.ts 3396–3413 | isWatchdogStalled. An active tool suppresses a stall even after both time thresholds. Preserve the separate clock observations at the boundary. | 3 × 182 × 1 = 546 |
| 9 | web/server.ts 3014–3018 | isPendingChoiceVisible. Include the exact 24-hour cutoff and exclude malformed dates. | 1 × 155 × 3 = 465 |
| 10 | mcp/session-tools.ts 551–558 | digestWindow. An unknown beforeMessageId expires. A full page ending at the first row is complete only for a complete source. | 3 × 60 × 2 = 360 |

## History paging on the base revision

Local selection and the fleet session view request an initial transcript.
Codex starts at the latest 100 events. An older-page request carries an opaque
nextCursor. Upward movement within 64 px of the top, an upward wheel at zero
and the earlier-events button call the same guarded reader. A non-Codex page
uses forward order and a manual continuation.

The web route resolves the exact session and delegates to the adapter. Codex
normally uses descending native item pages. An unsupported first native call
can fall back to a paged rollout reader. Older pages preserve their source.
The UI validates the response scope, merges the owned page and restores the
visible event's DOM position. The details poll can independently refresh the tail.

The top-edge trigger depends on a previous scroll measurement, fresh cursor,
loading flag and request ownership. A request skipped while loading need not
receive a new scroll event when loading ends. This is a source-level example
of why the trigger is hard to test, not a browser diagnosis. The candidate
decision takes previous/current position, gesture, paging direction, cursor
and request state as data. Network fetch, React state and layout measurement
belong in the shell. The reverse-scroll fix is owned by hx/history-scroll.
