# Harness comparison

`bench.py` gives the same real tasks to several agent harnesses. A task is a merged commit: the agent gets the tree before it plus its tests, and the original tests judge the result in the end. The harnesses must be installed on the machine; paths and model ids are at the top of the file. It is run by hand, not in CI, because every run spends model limits.

    bench.py REPO OUT --harness fastagent,opencode,opencode-clean --model astra-low --repeat 2 --jobs 6

`opencode` is OpenCode as our workers have it. `opencode-clean` has no MCP servers, plugins, skills or global rules of the machine, so it shows what the harness itself costs.

The report core is the dependency-free Rust tool in `report/`. The Python entry point runs it with Cargo, so Rust and Cargo must be available to print the final summary.

The summary separates original-test passes from **clean** successful runs
(passing judge and an explicitly recorded zero exit), and counts timeouts,
explicit request caps, nonzero exits and unknown endings separately. A cap
is labelled only when the receipt says so, not inferred from a nonzero
exit. Older rows without termination evidence are unknown, not clean.
Token and time means still include the observed data for all runs; they
are not estimates of cost to a clean completion.

## 2026-12-29, Astra, low effort, six tasks twice, server-100

Means per run. `prompt` includes cached tokens.

| Harness | Passed | Seconds | Prompt | Uncached | Output | Calls |
|---|---|---|---|---|---|---|
| FastAgent 0.11.8 | 12/12 | 64 | 61,206 | 13,743 | 1,344 | 5.8 |
| OpenCode, our setup | 12/12 | 88 | 331,424 | 42,674 | 1,745 | 8.1 |
| OpenCode, bare | 11/12 | 66 | 182,364 | 30,243 | 1,542 | 6.7 |

Limits of this measurement: the tasks are small, and nearly every run passed, so it compares cost and not ability. FastAgent ran without our MCP tools. The bare arm ran after the other two, not beside them.

## 2026-12-31, GLM 5.4, two tasks, server-100

Both harnesses used `glm-max`, the same Z.AI coding endpoint and the same
task prompts and tests, once per harness. FastAgent 0.11.9 used a model
overlay with the `zai-org/glm-5.4` code-mode profile; OpenCode 2.6.7 ran
with a clean configuration. Both ran in isolated workspaces, with a
110-second cap per run and provider usage collected at the relay. The
relay identified each harness by its own name. Task `55328409b` was not run.

| Task | Harness | Solved | Seconds | Observed provider prompt tokens | HTTP 429 (`1302`) |
|---|---|---|---:|---:|---:|
| `ed3cd9012` | FastAgent | No | 15.4 | — (no accepted calls) | 2 |
| `ed3cd9012` | OpenCode | No (timeout) | 110.5 | 111,427 (usage on 6 of 7 accepted calls) | 2 |
| `e80d17fe0` | FastAgent | No | 12.7 | — (no accepted calls) | 2 |
| `e80d17fe0` | OpenCode | No (timeout) | 110.5 | 176,125 (usage on all 8 accepted calls) | 7 |

Prompt totals include cached tokens. FastAgent's shorter times are times
to failure, not speed wins. OpenCode made progress after some retries
but neither arm passed either task. This run does not establish that
FastAgent is no worse, nor that GLM uses as few tokens as GPT in FastAgent.
The provider reported rate limiting, not a harness-policy refusal.
Raw receipts are on server-100 in
`~/herder-artifacts/harness-bench/fast-agent-runs-glm/`.

### Follow-up: same task with bounded rate-limit backoff

One sequential pair on `glm-max`, same model, task and judge. The relay
paced upstream requests and retried explicit `1302` responses at 9 and
19 seconds if no `Retry-After` was provided, with at most 22 upstream
attempts per arm and a 210-second wall-clock cap. The relay honored a
provider-specified `Retry-After` by passing it to the caller, not
retrying earlier. Task `55328409b` was not run.

| Task | Harness | Solved | Seconds | Observed provider prompt tokens | HTTP 429 (`1302`) |
|---|---|---|---:|---:|---:|
| `ed3cd9012` | FastAgent | No (timeout) | 210.2 | 109,298 (usage on 8 of 8 observed accepted calls) | 4 |
| `ed3cd9012` | OpenCode | No (timeout) | 210.2 | 247,655 (usage on 10 of 11 observed accepted calls) | 3 |

Z.AI accepted GLM 5.4 requests from FastAgent under its own name.
Neither harness changed the workspace or passed the judge, so the lower
observed token count does not establish a lower cost per solved task.
Production routing stays on OpenCode. Raw receipts are in `paced-pair/`
under the directory above.

### Follow-up: second task with the same backoff

One sequential pair on `glm-max` for `e80d17fe0`, the other task from the
initial comparison, with the same request cap and a 240-second wall-clock
cap. Both arms received the same original Python judge. All observed
accepted responses reported model `glm-5.4`.

| Task | Harness | Solved | Seconds | Observed provider prompt tokens | HTTP 429 (`1302`) |
|---|---|---|---:|---:|---:|
| `e80d17fe0` | FastAgent | No (relay request cap) | 201.2 | 448,150 (usage on 21 of 21 observed accepted calls) | 1 |
| `e80d17fe0` | OpenCode | No (timeout) | 240.5 | 626,670 (usage on 16 of 17 observed accepted calls) | 0 |

Neither harness created the required script; the judge failed to import it
in both arms. FastAgent's final HTTP 422 came from the local bench request
cap, not Z.AI. The lower observed token count still does not show savings
on a solved task or establish parity with the Astra result. Keep the
existing OpenCode routes. Raw receipts are in `paced-second-task/` under
the directory above.

### Follow-up: release fixture, without observed rate limiting

One sequential pair on `glm-max` for `0949a4e81`, a different fixture from
the same bench, with the same relay caps and 240-second wall-clock cap.
Both harnesses received the same prompt and the two original Python test
files. Task `55328409b` was not run.

| Task | Harness | Solved | Seconds | Observed provider prompt tokens | HTTP 429 |
|---|---|---|---:|---:|---:|
| `0949a4e81` | FastAgent | No (timeout) | 240.3 | 530,176 (usage on 17 of 18 observed accepted calls) | 0 |
| `0949a4e81` | OpenCode | No (timeout) | 240.5 | 399,372 (usage on 11 of 12 observed accepted calls) | 0 |

All observed provider responses were HTTP 200 and reported `glm-5.4`.
Neither harness changed the workspace or passed either test file.
FastAgent used 32.8% more observed prompt tokens in this pair. Both arms
use the same provider fields: total input is `usage.prompt_tokens`, which
already includes `usage.prompt_tokens_details.cached_tokens`. Cache reads
are not added again. Subtracting them gives 64,576 observed uncached
tokens for FastAgent vs 63,692 for OpenCode. Of the 130,804 extra prompt
tokens, 129,920 were cached reads. FastAgent made more calls with measured
usage (17 vs 11), despite averaging fewer prompt tokens per measured call.
The FastAgent session history records actual `exec_sandbox` calls, mostly
to read and search files: the overlay did not silently disable code mode.
These incomplete totals are not usage per solved task.

The saved receipts confirm that both arms timed out on `ed3cd9012`
(210 s) and `0949a4e81` (240 s). On `e80d17fe0`, only OpenCode hit the
wall-clock cap; FastAgent hit the local request cap first. None of the
three pairs supports switching worker routes. Raw receipts are in
`paced-0949/` under the directory above.

### Follow-up: 30-minute wall-clock budget on two easy fixtures

Two sequential pairs on `glm-max`, one run per harness per fixture, with
order reversed on the second fixture. Same clean, isolated harness setup
and original Python judges; no Rust builds or live notifications. The
budget was 30 minutes per arm, with a separate cap of 40 upstream
attempts per arm to limit plan usage. Task `55328409b` was not run.
All 133 upstream requests returned HTTP 200 with GLM 5.4 and token usage.
The table counts all calls, including OpenCode's auxiliary requests.

| Task | Harness | Original judge | Harness end | Seconds | Calls | Prompt | Uncached |
|---|---|---|---|---:|---:|---:|---:|
| `ed3cd9012` | FastAgent | 16/16 | Local cap (422) | 548.2 | 40 | 1,524,134 | 92,518 |
| `ed3cd9012` | OpenCode | 16/16 | Clean exit | 652.0 | 25 | 1,441,819 | 88,475 |
| `e80d17fe0` | OpenCode | 4/4 | Clean exit | 500.2 | 28 | 1,441,783 | 89,271 |
| `e80d17fe0` | FastAgent | 4/4 | Local cap (422) | 444.5 | 40 | 1,220,933 | 67,013 |

Neither harness edited the judges. Request shapes and session histories
confirm FastAgent advertised and executed `exec_sandbox` on both tasks.
Both FastAgent patches passed, but both turns needed another call when
the relay stopped them. The 422s were not Z.AI refusals. FastAgent used
5.7% more prompt tokens on the first task and 4.8% fewer in aggregate
**up to the cap** (2,745,067 vs 2,883,602; uncached 159,531 vs 177,746).
These figures and the shorter times are not costs or times to clean
completion. The same fixtures on Astra in FastAgent used 45,970–58,075
prompt tokens per clean run. FastAgent did not reach that budget or
complete its turns within this bench budget.

**Decision:** keep OpenCode for both GLM worker places. Both harnesses
produced passing patches, but only OpenCode ended both turns normally.
The live checks for account attribution and item return on provider
refusal were not run. Raw receipts, request shapes and judge logs are in
`followup-30m/` under the directory above.

Four server-100 overlays are staged under
`~/herder-artifacts/fast-agent/home/model-overlays/`: GLM 5.4 and 5.3 Flash
on `glm-pro` and `glm-max`, all with code-mode profiles. The separate
`bin/fast-agent-glm-candidate` under the same FastAgent installation reads
only the selected account's existing key file at launch. No production
launcher, account mapping or worker route was changed.

For a future cutover, use the candidate key wiring, keep the OpenCode
routes, and register the FastAgent prefixes in `accountPlaces` so project
account restrictions still apply. The existing `places` map has one
`instance` per GLM model, not per account: hand-out expands that place to
both accounts with the same instance. Editing `instance` would therefore
switch both accounts, not just `glm-pro`. A `glm-pro`-only pilot needs an
account-specific route without changing Herder's account selection. Back up
`worker-models.json` before any cutover; the existing shared setting for
each GLM model is `instance: opencode-noticeplace-local`.
