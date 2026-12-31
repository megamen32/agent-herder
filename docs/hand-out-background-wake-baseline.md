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
- Installed OpenCode advertises a job list and per-job cancellation with a
  quiet option (no cancellation notice). Quiet cancellation of a running job
  is not enough on its own: a job that finishes between observation and
  cancellation can already have queued or delivered its completion. The
  adapter must not advertise settlement until it can fence this race at the
  native boundary, without discarding real letters or touching persistent
  deployments. Fall back with a named capability warning in the item.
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

## After rollout

Pending. For the first complete 24 hours after deployment, run the same report
against the worker database with \`--hours 24 --end <rollout time + 24 hours>\`.
Record the rollout revision and timestamp alongside the count and usage.
