# Hand-out OpenCode CI watchers: baseline and acceptance

## Before rollout

On server-100, the OpenCode v2.6.7 database showed **71 additional assistant
turns in 26 hand-out chats** between 28 Dec 2026 15:00 and 31 Dec 2026 15:00 MSK.
The reported `bh 118 stranger install test` chat accounted for 11 turns.

| Native usage field | Total | GLM Max 5.4 |
| --- | ---: | ---: |
| Input tokens | 4,752,100 | 2,519,824 |
| Output tokens | 254,473 | 185,514 |
| Reasoning tokens | 507,813 | 355,551 |
| Cache read tokens | 130,566,950 | 76,404,928 |
| Cache write tokens | 0 | 0 |

OpenCode stored cost `0` for all 1,028 model records in those windows. This
does not measure subscription quota debits or GitHub API calls. The report
examined 903 local `hand-out · …` chats; it counts only a new assistant turn
whose first input after a terminal `done` or `waits` and idle marker is a
native shell-job result. It does not join workflow acceptance receipts or
cover other hosts. Several notifications in a single turn count once.

```sh
python3 scripts/report-hand-out-background-wakes.py \
  --db ~/.local/share/opencode/opencode.db --end 2026-12-31T15:00:00+03:00
```

## Native boundary and rollout

OpenCode 2.6.7 uses `ctx.tool.hook("execute.before", …)` for `shell`, not the
legacy `tool.execute.before` hook. The installed Herder keys plugin is the
bridge; Rust answers through the existing `herder-http --hook` entry point.
The hook only rejects recognized GitHub check watchers, including simple sleep
loops, in Herder hand-out chats with a native workflow input receipt.
It also intercepts a foreground watch: OpenCode can promote a long-running
foreground shell to the background on timeout. One-shot `gh pr checks`,
persistent jobs and unrecognized shell commands are not rejected. There is
no cancellation of jobs that already exist, no change to the fresh-worker
route on failed checks, and no global session interrupt. General settlement
of arbitrary background jobs is not supplied by this fix (OpenCode #77727).

The isolated fixture uses a real OpenCode server and a fake model and `gh`
binary. Before the bridge, the observation was:
`waits received; native shell jobs: 1; watcher started: 1; post-answer model requests from watcher: 1; Herder feedback seen: 0.`
With the bridge and an isolated stand-in that returns the policy's denial
for the exact fixture input:
`waits received; native shell jobs: 0; watcher started: 0; post-answer model requests from watcher: 0; Herder feedback seen: 1.`
The stand-in tests native hook delivery and rejection, not the Rust policy.

To run the same fixture against the matching built Herder binary, use the
real installed OpenCode binary (not the service-selecting launcher):

```sh
python3 -uB tests/native/launch.py \
  --ro-bind "$PWD/integrations/opencode/agent-herder-keys.js" -- \
  python3 -uB "$PWD/tests/native/opencode_hand_out_watch_probe.py" \
  --opencode "$OPENCODE_BIN" --hook-binary "$HERDER_BIN" \
  --plugin "$PWD/integrations/opencode/agent-herder-keys.js"
```

On 1 Jan 2027, the same command ran on server-100 with OpenCode v2.6.7 and
`herder-http` from [the integration CI build at `b49354e9`](https://github.com/megamen32/agent-herder/actions/runs/53070744461/artifacts/18375388942).
Both the watcher policy and the plugin match #2142. Output:
`waits received; native shell jobs: 0; watcher started: 0; post-answer model requests from watcher: 0; Herder feedback seen: 1.`
The model and `gh` are fixture doubles; the plugin, OpenCode server and
Herder hook binary are real. This verifies admission, not workflow settlement.

### A shell already running at the reply boundary

Append `--already-running` to the same command for the red case. The model
starts a finite fixture shell outside the CI-watch admission rule. The shell
records its PID before the model replies; the probe sees the finished `waits`
and idle in OpenCode before checking the job and process and releasing it.
Expected acceptance: the job and process are already gone and the fixture model
receives no request from the shell. This probe uses the native reply as the
boundary; it does not simulate or claim a Herder workflow acceptance receipt.
Observed on the same binaries:
`waits received; native shell jobs still running: 1; fixture process alive: 1; post-answer model requests from shell: 1.`

[OpenCode #77727](https://github.com/anomalyco/opencode/issues/77727) remains
open. OpenCode exposes per-job quiet cancellation, but [v2.7.0's job registry](https://github.com/anomalyco/opencode/blob/v2.7.0/packages/core/src/job.ts)
returns without suppressing a notice when that job is already settling.
`experimental.idle` is observational and is skipped when input is pending.
Deleting a pending inbox entry, archiving, and interrupting aren't a wake
gate; interrupt may stop a real prompt and doesn't clean up these jobs.
No production cancellation or wake suppression was enabled by this probe.
The [explicit stop/archive path](opencode-stop-archive.md) does not add a
reply-boundary settlement hook.

Missing harness capability: opt-in, input-scoped settlement that holds
job-driven wakeups at the reply boundary, then atomically cancels the input's
transient shells and suppresses their notifications when Herder accepts that
exact reply. It must leave persistent services and deploys running and admit
later real prompts. Do not advertise the capability based on quiet cancel
alone. Once native support exists, acceptance also needs to drive the actual
Herder receipt and verify both a persistent service and a later real prompt.

### Rollout and next sample

On 1 Jan 2027, the running server-100 binary was `f749fc82`, the latest green
`main` was `61449875` (neither includes #2142), and the installed OpenCode
plugin predated #2142. The matching `main` build was queued; the isolated
integration artifact is not evidence of rollout.

Roll out the Herder binary and refresh the existing OpenCode plugin file per
[the installation note](agent-plugin.md). Check a fresh native plugin load;
a file update does not prove that already running instances use its bytes.
Record the activation timestamp. **At +24 h: pending rollout.** Run the same
report with `--hours 24 --end <activation plus 24 hours, with offset>` and
append the number of turns, chats and token usage here. Compare to the
72-hour baseline (23.7 turns per day), and note whether residual wakes came
from uncovered jobs or instances without the updated plugin.
