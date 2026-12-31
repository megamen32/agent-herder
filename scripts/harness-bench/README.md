# Harness comparison

`bench.py` gives the same real tasks to several agent harnesses. A task is a merged commit: the agent gets the tree before it plus its tests, and the original tests judge the result in the end. The harnesses must be installed on the machine; paths and model ids are at the top of the file. It is run by hand, not in CI, because every run spends model limits.

    bench.py REPO OUT --harness fastagent,opencode,opencode-clean --model astra-low --repeat 2 --jobs 6

`opencode` is OpenCode as our workers have it. `opencode-clean` has no MCP servers, plugins, skills or global rules of the machine, so it shows what the harness itself costs.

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
FastAgent used 32.8% more observed prompt tokens in this pair, including
cached tokens; the incomplete totals are not usage per solved task. The
three paced pairs do not support switching worker routes. Raw receipts
are in `paced-0949/` under the directory above.

Four server-100 overlays are staged under
`~/herder-artifacts/fast-agent/home/model-overlays/`: GLM 5.4 and 5.3 Flash
on `glm-pro` and `glm-max`, all with code-mode profiles. The separate
`bin/fast-agent-glm-candidate` under the same FastAgent installation reads
only the selected account's existing key file at launch. No production
launcher, account mapping or worker route was changed.

After a comparable successful run, use the candidate key wiring in the
FastAgent worker, retain both OpenCode account routes, and add the matching
FastAgent prefixes to `accountPlaces` so project account restrictions also
apply there. Back up `worker-models.json`, then change only `instance` on
the two GLM places to `fast-agent-local`, keeping model IDs and Herder's
account choice. Roll back by restoring `instance: opencode-noticeplace-local`
on both places. Live hand-out and closure on both accounts, quota
attribution, and item return with the provider's refusal reason remain
unverified.
