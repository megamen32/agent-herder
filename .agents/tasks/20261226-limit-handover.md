# Hand the coordinator's work to a deputy at a real Claude limit

Goal: when the Claude limit ends, Astra continues the coordinator's work and then returns control. herder does it by itself.

## Known
- `limit-handoff` (crates/herder/workflows/limit-handoff.json, application/claude_web_parent/limit_handoff*, docs/limit-handoff.md) never took over at a real limit: nothing produces its `rate_limited` event, only a manual workflow_run starts it.
- Real limit recorded 26.12.2026 in a claude.ai session's events (newest first in /v1/code/sessions/<cse>/events; `recent` in adapters/claude/web.rs reads that page and drops these events, because `message()` keeps only said text). The refusal, 03:25:30Z:

```json
{"type":"rate_limit_event","rate_limit_info":{"isUsingOverage":false,"overageDisabledReason":"org_level_disabled","overageStatus":"rejected","rateLimitType":"five_hour","resetsAt":1798260000,"status":"rejected","unifiedWindows":{"five_hour":{"resetsAt":1798260000,"status":"rejected","surpassedThreshold":1,"utilization":1},"seven_day":{"resetsAt":1798578000,"status":"allowed","utilization":0.68}}}}
{"type":"result","subtype":"success","is_error":true,"api_error":"usage_limit_reached","api_error_status":429,"api_error_type":"rate_limit_error","terminal_reason":"api_error","result":"You've hit your 5-hour limit · resets 4:40am (UTC)"}
```

- Five minutes earlier the same session had status `allowed_warning`, utilization 0.99: not a limit. At 04:41:19Z, after the reset: `allowed`, resetsAt 1798278000, utilization 0.02.
- The envelope inside the endpoint's `payload` was read through another client. Accept the type at the top level as above, do not invent more shapes; it is proven on the live endpoint after rollout.
- `claude()` in adapters/limit_resets/usage.rs already parses rate_limit_info: reuse it.
- The coordinator's session is replaced several times a day. The return on 26.12 failed with cloud_session_archived because it went to a `session_` id. The lasting address is the channel, `claude-web:chan_…`; checked live, delivered.

## PR 1: see that a claude.ai chat is stopped by its limit
A read through the claude-web owner that takes `claude-web:chan_…` or a session and answers `{status: "limited"|"ok"|"unknown", window, resets_at_ms, seen_at}`. For a channel resolve its present session first. One page of newest events; calls that do not ask for the limit must not pay for it (an option on session_status is fine). Pure decision: limited only if the newest rate_limit_event is `rejected` and its reset is in the future; a later `allowed` clears it; no event means unknown. Callable from workflows through `herder(tool, args)` as a read. Failing test at the external boundary first (fake HTTP endpoint with the recorded events, then the MCP call).

## PR 2: the handover, REPLACING the old limit-handoff
A workflow in the style of workflows/hand-out.ts, cron every minute; decisions pure with unit tests. State `config`: `{enabled, channel, route:[{instance_ref, model}], folder, project, brief}`. No harness or project names in core, only in config.

1. Each tick reads the limit of `channel`. Limited, at least 10 minutes left, no handover yet for this channel and reset: record it durably BEFORE starting, then `ask()` the deputy on the route (questions: false). Overlapping ticks or a restart never start two deputies for one reset. Busy herder or an unknown answer: look again next tick.
2. The brief is built at the start: config.brief (project rules, allowed and forbidden) plus whom it deputises for, the reset time, open items of goal_list, unread important letters to the coordinator role if readable, and: work until the reset, keep a report, take nothing new after it, answer with done / in progress / questions.
3. An answer more than 10 minutes before the reset: let it go on with its last report as context, at most 6 times. If the limit clears early, hand back then.
4. Hand back at the reset: the report goes to `channel` (never a session id) with a stable key per channel and reset, so it arrives exactly once; repeat only errors that certainly sent nothing. Also a mailbox letter to the coordinator role with the same nonce. No answer 15 minutes after the reset: say so and name the deputy's session_ref.
5. Remove the old mode: limit-handoff.json, the limit_handoff module and its decide functions, ingress/same_input in workflows/app_admit.rs, native_decision entries, `reset` in mcp_create/port.rs, `ready` in owner_callbacks/readiness.rs, tests, doc text. First check what in it is better (keyed retries, an unknown outcome is never repeated) and carry it over. Keep `not_before_ms` if something else uses it.
6. End-to-end test with fakes: recorded event, exactly one deputy, reset, exactly one report at the channel; also restart in the middle, archived session, early answer, silent deputy. Rewrite docs/limit-handoff.md: how to switch it on and off, state.

## Rules
AGENTS.md; TDD, functional core, files under 600 lines (hard limit 800), fail open with a warning. At most 3 review rounds, leftovers to ROADMAP.md. No cargo build or test on server-100: CI builds. Merge with fresh main, merge when green, delete the branch and worktree. Do not deploy or restart herder, change live settings or workflow state, or touch BezHands, keys or data. Questions go to the Claude thread that started the work, not to the owner. Every PR body starts with exactly:

```
<!-- claude-projects-attribution: {"github_login":"megamen32"} -->
_Requested by **h0rm0vi** · [project thread](https://claude.ai/code/project/chan_014JADyr4bYBVmxFEcaAgG3g?thread=cmsg_014JADyr4bYBVmxFEcaAgG3g6CygAupkNqfshdT5v2U5gr)_
```
