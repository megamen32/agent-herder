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

The report examined 903 local chats titled `hand-out · …`. A qualifying
window begins after an idle marker following a final `done` or `waits`
answer, starts with a native shell-job result, contains an assistant
message, and ends at the next idle without an intervening user message.
Several notifications in one window count as one turn. Model usage includes
the assistant and compaction records in the window. This is a conservative
count of visible chat turns: it does not join workflow acceptance receipts,
count notifications delivered mid-turn as new turns, or cover other hosts.

Reproduce the read-only report (no messages or commands are printed):

```sh
python3 scripts/report-hand-out-background-wakes.py \
  --db ~/.local/share/opencode/opencode.db --end 2026-12-31T15:00:00+03:00
```

## Red probe at the OpenCode HTTP boundary

On server-100, the installed OpenCode v2.6.7 started a fake-model turn after a
completed `waits` answer. The fixture waited for that exact terminal answer,
confirmed one live shell in the same session, then released its file barrier.
No user input was sent after the original prompt. The fake provider received
a new request with the shell's `<background-result>`, and the quiet cancel of
the job from the earlier snapshot still returned HTTP 204.

Run this expected-red probe in the existing disposable native test stand,
using the installed native binary (not the service-selecting launcher):

```sh
export PATH="$HOME/.npm-global/bin:$PATH"
python3 -uB tests/native/launch.py -- \
  python3 -uB "$PWD/tests/native/opencode_worker_end_probe.py" \
  --opencode "$(readlink -f "$(command -v opencode)")"
```

```text
Native waits answer is terminal; 1 background shell is still running.
Quiet cancel HTTP 204; model turns started by the shell result: 1.
RuntimeError: a completed shell started another model turn after the waits answer
```

This deliberately exercises the losing side of a read-then-cancel race. It
proves an HTTP 204 is not evidence that the completion was fenced. It does
not drive Herder's acceptance, test persistent-work survival, or substitute
for the hand-out acceptance test below. [OpenCode's open archive-wake PR][archive]
would suppress the automatic wake for archived sessions; it does not stop
shells or provide a hand-out settlement operation for a session that must
remain available to letters.

## Remaining runtime work

- The native OpenCode workflow reader in
  `owner_native_opencode/observation.rs` withholds the terminal answer while
  `has_job` is true. In an opted-in hand-out, distinguish the completed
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
- The native dependency is tracked in [OpenCode #77727][settle]. Opt in
  before dispatch so the server can hold background-result wakeups at the
  reply boundary. Sending a cleanup request after observing the answer is
  too late if a job result has already started another model request. Bind
  acceptance to the exact worker input and final reply. Acceptance must
  leave persistent work and real inbox items alone and acknowledge only
  after the covered jobs stop and their notifications can no longer wake
  the session.
  OpenCode already records `persistent: true` for explicitly persistent shell
  jobs when that tool option is enabled; use the native marker rather than
  guessing from command text.
  Repeating settlement for the same reply must read back the same result. Only
  then should the adapter declare support in AHAP; no capability by inference
  from OpenCode version or the presence of the job-cancel endpoint.
- The previous draft reaped local FastAgent/Claude CLI descendants. It
  does not control OpenCode's session jobs and cannot distinguish an
  intentionally surviving local service from an incidental watcher. Do not
  use process-tree reaping as the substitute for this hand-out capability.
- Outer acceptance: on an isolated OpenCode instance, create a hand-out whose
  assistant answers `waits` while a controlled shell job is still running.
  Assert that Herder accepts the answer, the native job is gone, releasing
  the command's completion barrier starts no additional assistant turn,
  and a separately registered persistent job survives. Also exercise a
  completion that is already queued when the answer is accepted. Send a
  real follow-up only to prove it is still admitted; a failed check must
  open a fresh worker, not reuse the completed chat.

[cancel]: https://github.com/anomalyco/opencode/blob/v2.6.7/packages/core/src/job.ts#L680-L706
[api]: https://github.com/anomalyco/opencode/blob/v2.7.0/packages/protocol/src/groups/job.ts
[archive]: https://github.com/anomalyco/opencode/pull/75498
[settle]: https://github.com/anomalyco/opencode/issues/77727

## After rollout

Pending. For the first complete 24 hours after deployment, run the same report
against the worker database with `--hours 24 --end <rollout time + 24 hours>`.
Record the rollout revision and timestamp alongside the count and usage.
