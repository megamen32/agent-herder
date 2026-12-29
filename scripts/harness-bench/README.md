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
