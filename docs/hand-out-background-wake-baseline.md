# Hand-out workers: background-shell wake baseline and acceptance

## Before rollout

On server-100, the local OpenCode v2.6.7 database showed **71 additional
assistant turns in 26 hand-out sessions** from 28 Dec 2026 15:00 to 31 Dec 2026
15:00 MSK. The `bh 118 stranger install test` chat in the owner's report
accounted for 11 such turns.

| Native usage field | Total | GLM Max 5.4 |
| --- | ---: | ---: |
| Input | 4,752,100 | 2,519,824 |
| Output | 254,473 | 185,514 |
| Reasoning | 507,813 | 355,551 |
| Cache read | 130,566,950 | 76,404,928 |
| Cache write | 0 | 0 |

OpenCode stored cost `0` for all 1,028 model records in those windows;
this does **not** establish zero subscription cost. The database does not
attribute provider quota debits or GitHub API requests to these turns.

The report examined 903 local chats titled \`hand-out · …\`. A qualifying
window begins after an idle marker following a final \`done\` or \`waits\`
answer, starts with a native shell-job result, contains an assistant
message, and ends at the next idle without an intervening user message.
Several notifications in one window count as one turn. Model usage includes
the assistant and compaction records in the window. This is a conservative
count of visible chat turns: it does not join workflow acceptance receipts,
count notifications delivered mid-turn as new turns, or cover other hosts.

Reproduce the read-only report (no messages or commands are printed):

\`\`\`sh
python3 scripts/report-hand-out-background-wakes.py \
  --db ~/.local/share/opencode/opencode.db --end 2026-12-31T15:00:00+03:00
\`\`\`

## Remaining runtime work

- The native OpenCode workflow reader in
  \`owner_native_opencode/observation.rs\` withholds the terminal answer while
  \`has_job\` is true. In an opted-in hand-out, distinguish the completed
  assistant response to the exact prompt from the outstanding shell jobs;
  validate the outcome before performing cleanup. Do not change what
  ordinary interactive chats report as busy.
- The server-100 OpenCode v2.6.7 `/openapi.json` exposes per-job quiet
  cancellation and cancellation of *undelivered* inbox items, but no combined
  settlement operation. The [v2.6.7 implementation][cancel] explicitly skips
  quiet cancellation once the job is settling; the HTTP handler returns no
  content even in that case. Listing the inbox to remove the notification
  leaves another race: its delivery can win before the delete. A session
  interrupt is not scoped to the shell notification and can also interrupt a
  real follow-up. The [v2.7.0 API][api] still only offers per-job cancellation.
- Until a native operation supports this guarantee, Herder accepts the answer
  as before and adds an OpenCode capability warning to the item's structured
  `done` or `waits` result. It does not claim that cleanup happened or change
  interactive busy detection. Neither `quiet` cancellation nor `interrupt`
  is advertised as settlement.
- The missing operation should bind the exact worker input and final reply.
  Its native fence must serialize with background shell-result admission, so
  an already queued result cannot start a model request after success, while
  an already admitted real letter can run. It must leave persistent work and
  real inbox items alone and acknowledge only after the covered jobs stop.
  Repeating settlement for the same reply must read back the same result. Only
  then should the adapter declare support in AHAP; no capability by inference
  from OpenCode version or the presence of the job-cancel endpoint.
- The previous draft reaped local FastAgent/Claude CLI descendants. It
  does not control OpenCode's session jobs and cannot distinguish an
  intentionally surviving local service from an incidental watcher. Do not
  use process-tree reaping as the substitute for this hand-out capability.
- Outer acceptance: on an isolated OpenCode instance, create a hand-out whose
  assistant answers \`waits\` while a controlled shell job is still running.
  Assert that Herder accepts the answer, the native job is gone, releasing
  the command's completion barrier starts no additional assistant turn,
  and a separately registered persistent job survives. Also exercise a
  completion that is already queued when the answer is accepted. Send a
  real follow-up only to prove it is still admitted; a failed check must
  open a fresh worker, not reuse the completed chat.

[cancel]: https://github.com/anomalyco/opencode/blob/v2.6.7/packages/core/src/job.ts#L680-L706
[api]: https://github.com/anomalyco/opencode/blob/v2.7.0/packages/protocol/src/groups/job.ts

## After rollout

Pending. For the first complete 24 hours after deployment, run the same report
against the worker database with \`--hours 24 --end <rollout time + 24 hours>\`.
Record the rollout revision and timestamp alongside the count and usage.
