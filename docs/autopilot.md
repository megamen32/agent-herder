# BezHarness autopilot

## Turning Autopilot on

The durable current-session switch has one owner per harness:

| Harness | Control |
|---|---|
| Codex | `/autopilot` skill, Codex Stop hook |
| Claude Code | `.claude-plugin` `/autopilot`, Claude Code Stop hook |
| Hermes | extension `register_command`, Hermes completion hook |
| OpenCode 2 | BezHarness `autopilot_set` MCP tool, native turn event |
| OpenCode 1 (legacy servers) | `integrations/opencode/agent-herder-autopilot.js`, `session.idle` event |
| Z.ai, ChatGPT | browser turn bridge in the herder process (no per-session command; the web Autopilot toggle still works) |

```text
/autopilot          # enable for the current session (plugin harnesses)
/autopilot status   # show the current-session switch
/autopilot off      # disable for the current session
```

OpenCode 2 no longer loads the v1 plugin contract, so its switch lives behind
the `autopilot_set` MCP tool (`action: on | off | status`), and its Stop
judgement is triggered by BezHarness's own subscriber to the native
`session.execution.*` event stream instead of a plugin hook. The policy already
lists `opencode`, so a session is on by default unless the store or policy says
otherwise.

Codex loads the bundled `autopilot` skill and keeps using its native `Stop`
hook. Claude Code loads the native `.claude-plugin` package, captures the exact
`CLAUDE_CODE_SESSION_ID`, and invokes the shared judge from its `Stop` hook.
Hermes loads the extension under `integrations/hermes/agent-herder-autopilot/`,
registers the real slash command with `register_command`, and invokes the same
judge at `on_session_end`.

All of them write one durable current-session switch to
`$AGENT_HERDER_AUTOPILOT_STATE_DIR/sessions.json`. A continuation for OpenCode
goes through the session's own inbox (OpenCode 2 cannot address its sessions
from the standalone CLI); every other harness returns the next goal through its
native hook continuation, and agent-resume stays the durable fallback whenever a
native admission fails. Hermes injects an automatic next goal
or a selected NoticePlace choice into its bound session. A selected Claude
Code choice resumes the exact session through Agent Resume.

The web session inspector exposes the same durable switch as an **Autopilot**
toggle. It does not create a second policy: changes made on the website are
immediately visible to `/autopilot status`, to `autopilot_set status`, and to
the next Codex Stop hook, Claude Code Stop hook, OpenCode turn event, or Hermes
completion hook for that exact session.

## A goal in an OpenCode or ChatGPT session

`/goal <text>` starts a supervised run toward that text; the text may take several lines. The leader reviews every
finished answer and either accepts the result, sends the executor what is missing, or pauses the run. `/goal off`
stops it, and another `/goal <text>` replaces it. A session a human stopped ends its run within a minute, without a callback. `/autopilot` still works: there the goal is derived from the chat. Text after either command may begin on its line and take several lines.
Sessions that existed before are never picked up, only a command sent after the feature was switched on starts a run.
If the provider refuses the first turn (no login, quota, an outage), the callback thread hears it once, within a minute, with the reason.
The goal is kept: its run begins with the first answer in that session. A turn a human broke off is not reported. Only OpenCode names such a failure so far.

- If the agent declared its goal with `goal_set` and its `session`, the leader sees the declared state, note and to-do
  list as the model's own claim. When the leader returns the work, the goal becomes `active` again; when it accepts the
  result, `done`; after an off, `cancelled`. A goal last changed before the command belongs to an earlier task and is not shown.
  This works in accounts whose chats are herder sessions (`instance` is set); a ChatGPT browser profile runs `/goal` without it.
- The `session` in `goal_set` is what the agent says about itself, like every id in the mailbox: a claim, not a proof. It gives the
  leader facts to check and never counts as the owner's words.
- Before a review herder collects facts itself: the branch, uncommitted files and unpushed commits of the folder the session was
  opened in, the state and checks of the pull requests the answer links (`gh` of herder's user), and whether the files it names
  exist. What could not be read is `unknown` and stops nothing.
- `mention` of an account in the `autopilot` runtime settings is the name of the app the executor works through, with or
  without `@`: every new correction then starts with «Продолжай через @name.» (a pause notice does not, and a
  repeated delivery keeps the text it was created with). Users name their app differently, so there is no default, and
  without the setting nothing is added. The file is read on every sweep.
- Every chat with an open run is read every minute, up to 5 chats a tick; of the other chats one is read a minute.
- A work chat whose tab is closed is opened again, one chat a minute. Until then its run is
  kept by the stored record: a correction that is already decided is sent, and the time limit still counts. An answer of
  the summarizer or the leader waits for the tab, because a person may have written in the chat meanwhile.
- A new chat is held the same way until its first read, for at most an hour after the sweep first saw it: its
  `/autopilot` is not known before that read. Chats that were open when the autopilot was first turned on are not.
- One leader reviews every chat. If it gives no answer to a result for 4 minutes, the chat is told to go on with its next
  step, up to 3 results in a row; an answer that comes later is ignored. A result the executor itself declared done or blocked
  always waits for the leader, and a question that never reached the leader is asked again instead.
- A ChatGPT chat may stop seeing its tools. When the executor says so twice in a row, the leader answers `new_chat`: the run ends
  without a report, and herder opens a new chat of the same account with the goal and what is done. A task moves at most twice; then
  the run pauses and asks. A chat that came up without its first message gets it in place. If the
  new chat or its first message is never confirmed, the thread gets a report that says so. A session of another
  harness starts the task anew in place.
- A tool or service the executor works through may be down for a while (429, 502, 503, 504, `owner_unavailable`), or a CI check may still
  be running with nothing else to do. The leader answers `wait`, and the run goes on by itself after 2, 5, 10, 20, 30 and 60 minutes in a row; nobody is asked before that. A message in
  the session goes on at once. After the last wait the run pauses and asks.
- A long prompt or reason of the leader is cut, never refused.
- A question to the leader or the summarizer always fits one message (15000 of the 24000 UTF-16 units a page takes). What is too long
  loses its oldest corrections first, then the middle of the result, and the middle of the goal last; a gap names its size.
- The executor's words about the owner are not the owner. The leader can end the run as stopped by the owner only with the id of a
  message a person wrote in the session; otherwise it is asked once more, and then the thread that gave the task is.
- After 5 returned "done" or "blocked" claims the run pauses and asks that thread.
- The run pauses and asks the thread that gave the task after 20 corrections in a row, or after 3 results in a row that
  change nothing. Any message in the session resumes it and starts both counts again; without one it ends in 24 hours.

## Explicit stops in Codex and ZCode

A stop through BezHarness persists a fence for that native session before the
transport is interrupted. The Rust recovery owner respects the explicit stop
and owner-scope stop records from the compatibility service. If an old
record obscures an owner command, recovery waits for its release.

The Codex observer also records individual turns as `interrupted`. Rust
checks the latest native turn for a retryable failure, including HTTP 429,
even when an earlier turn has such a record. For crash recovery, an abort
record for the exact turn rules out treating it as unclosed. A terminal
native abort and a pending human question both prevent a continuation.

The fence survives restarts and blocks automatic delivery, retries, watchdogs,
handoffs and replacement sessions. Creating a related session accepts
`sourceSessions` (at most 32 verified native receipts); all supplied ancestors
are checked. Unknown sources fail closed. There is no automatic ancestry
inference for a new request that supplies no source receipts.

Only an explicit human resume/new request can clear the fence. API and MCP
message/resume requests default to automation and must set `humanRequested`
only for an actual human instruction. Native UserPromptSubmit callbacks include
prompt evidence; generated prompts are registered before native admission and
cannot clear a stop. Native callback release requires the supported hook to be
installed and loaded in that session; editing hook configuration alone does not
prove that an existing process reloaded it.

`GET /api/coordination/context?consume=0` exposes the boolean `humanStopHeld`
without draining the inbox. Stop-hook callers suppress continuation if this
field is missing, invalid or unavailable.

Codex supports `POST /api/sessions/codex/:id/archive` through the native
`thread/archive` operation. Active sessions and pending approvals/input are
rejected. Archiving preserves exact-ID history and the human-stop fence; it
does not resume, delete, or migrate the session. Other adapters return an
explicit unsupported error until they implement this optional operation.
An automatic cleanup caller must independently verify the completed readonly
controller receipt, resolved incident and absence of active jobs before using
this endpoint; the endpoint does not infer those facts from a session title.

Install the Claude Code surface through its supported plugin control plane:

```bash
claude plugin marketplace add /path/to/agent-herder --scope user
claude plugin install agent-herder@agent-herder-local --scope user
```

ZCode uses the native plugin under
`integrations/zcode/agent-herder-autopilot/`. Its `Stop` hook returns ZCode's
native continuation output for automatic next goals; it never starts an
app-server or connects to the Z.AI web relay. For a Telegram/NoticePlace
choice, the Stop hook exits immediately after persisting the question. An
explicit selection resumes the same native session through the existing
choice consumer; the hook does not hold the native turn open.

## Browser chats (Z.ai and ChatGPT)

Browser harnesses publish no native Stop hook and no turn events, so their
sessions reach Autopilot through the herder's own browser turn bridge instead
(`src/autopilot/browser-turn-observer.ts`). The bridge watches the adapters'
inventory: a session observed running and then idle has finished exactly one
remote turn, and the fingerprint of its newest messages becomes the immutable
turn identity of the durable Stop submission. The consumer then re-verifies
status, human stops, policy and staleness exactly as for hook-driven
harnesses, and a selected continuation is delivered through the same
supervisor send path with a stable idempotency key.

The same bridge owns the browser autocontinue watchdog. A running turn whose
remote update timestamp has not advanced for
`AGENT_HERDER_BROWSER_AUTOCONTINUE_STALL_MS` (default 20 minutes) counts as
stalled: one bounded continuation nudge per stalled burst goes through the
normal automation send path, so human stops and the automation admission
apply unchanged. Sessions without a real remote update timestamp carry no
honest stall evidence and are never nudged.

`AGENT_HERDER_BROWSER_AUTOCONTINUE=0` turns the watchdog off while turn
judging stays on. The bridged harness list defaults to `zai,chatgpt` and is
overridden with `AGENT_HERDER_BROWSER_AUTOPILOT_HARNESSES`.

## Crash recovery (Autocontinue)

Autocontinue restores an interrupted native turn in the same session. It does
not judge whether a normally completed answer has finished the user's task;
that decision belongs to Autopilot. Semantic inventory does not authorize a
recovery, and recovery never rolls over to a replacement session.

The web settings expose `recoverOnFailure` and `recoverOnDisconnect` (both
enabled by default), plus a separate `watchdogEnabled` timeout option (off by
default). A timeout is an explicit heuristic for a turn with no observed
progress, not proof that every long model call has failed. Existing explicit
watchdog settings are preserved.

`recoverWithinMinutes` (default 60, at most 2880) limits recovery by the age of
the session's last work: a human message or agent output. A failed recovery
attempt is not work, so a session that keeps failing also ages out. The owner
reads the setting before every start and before every send; no restart is needed.
`PUT /api/session-autostart` with only this field changes it.

At most three attempts follow one piece of work: at once, then after 2 and 10
minutes. A human message or agent output starts a new count. A refused account
or model (HTTP 401, 403 or 404, `provider.auth`, Codex `unauthorized`) is not
retried at all, because only a person can repair it. An overloaded Codex service
keeps its own growing pause instead of this limit. ChatGPT gets neither rule yet:
its adapter reports no HTTP status and dates the last work by the failed turn.

Recovery requires observed native turn identity and durable failure evidence.
Normal completion supersedes that evidence. Running sessions, pending human
input or approvals, human-stop holds, non-retryable admissions, and native
Codex subagent threads are excluded. The supervisor delegates recovery to this
single owner, so a second retry loop cannot bypass these settings.

### Native Rust Codex owner

Set `runner` to `service` in the trusted profile's `owner.codex_recovery`
section, bind the existing shared app-server socket and provide an explicit
recovery handoff. Start it with `herder_native_stdio --run-codex-recovery PATH`.
The service owns recovery for this profile and retains the same receipts and
stop checks. MCP remains available for session operations. Existing profiles
default to scheduling recovery through MCP. The service holds an exclusive
lock in the private Codex home until its active tick finishes on shutdown.
Transfer ownership before arming the service. On macOS the
[`launchd` template](../deploy/fleet/mac-codex-recovery.plist.in) starts it
on login and retries startup if the shared socket is still unavailable.

The Rust owner uses the existing automation driver to continue interrupted
turns in their original Codex threads. In its trusted owner profile, set `owner.codex_recovery`
with `autopilot_state_dir` pointing to the owner's existing
`session-autostart.json` and `codex-quota-guard.json` directory. Set this
binding where this owner controls the Codex runtime. For a shared Codex
app-server, bind the existing socket through `owner.ahap_env.AHAP_CODEX_SOCKET`
to observe its active and queued turns.

For a staged handoff, set `legacy_handoff.native_sessions` to the exact
thread IDs being transferred. To cover future Codex threads in a handed-over
workspace, add its exact native directory and provider to
`legacy_handoff.workspaces`, for example
`[{"cwd":"/work/project","provider":"opencodex"}]`. A profile can use both
selectors. Once every project on the instance has been
handed over, `legacy_handoff.instance_wide: true` enables discovery for the
whole instance. The owner reads recent native sessions in descending order
of activity and follows the cursor across polling cycles. Bind the existing
`human_stops`, `human_requests`, `choices` and `unfinished_sessions` files.
Start with the private `activation_file` absent. A wait-status decision of
`rust_recovery_handoff` fences the compatibility writer for that thread.
Stage the profile with the release coordinator's
`process-leases-candidate.py build --native-recovery-profile` option. This
build reuses the installed remote bridge pin and compiles the Rust binaries.
Verify this decision through the installed gate and reconcile outstanding
admissions from the previous owner, then atomically publish JSON `true` at
the activation path. Rust rereads existing holds and pending admissions
before submission.

The owner preserves the saved provider and model when continuing the same thread.
Codex can mark a native goal blocked when its last provider request fails.
The owner matches that goal update to the failed turn and checks the native
turn trigger. This also covers a goal turn with no user message. Clearing or
pausing the goal, an outstanding question, or a newer active turn holds recovery.
When a configured custom Responses provider exhausts its HTTP retries on a
generic 429, the owner rechecks the same failed turn after 30 seconds. It can
continue once on the saved provider and model, including after Codex unloads
the thread. A second 429 on the recovery turn retains its original receipt.
This also covers an explicitly configured Responses proxy that uses the Codex
login for authentication.
Built-in OpenAI and native subscription quota errors still use the configured
account quota policy.
The optional `fallback_routes` list accepts exact `workspace`, `provider`
and `model` triples. A provider switch requires the quota fallback setting
and fresh positive quota for that route. On Codex 0.170, an unloaded thread
with an overridable custom Responses provider can use the alternate endpoint
and bearer through its resume configuration. The thread keeps its native
provider ID. A thread using built-in OpenAI waits for its bound ChatGPT
account's native quota. A local OmniRoute Codex route uses
`omniroute` with its exact `endpoint`, SQLite `database`, `upstream_provider`
and `account`. The native bearer must be restricted to the selected account
and model. The quota observation must be at most five minutes old with an
unexpired usage window above the reserve. A lost acknowledgement is reconciled
against the same native thread using the stored request key.

### Native Rust OpenCode owner

Set `owner.opencode_recovery` on a trusted OpenCode v2 HTTP profile with
the same settings and optional handoff fields. Verify the handoff for
the selected OpenCode sessions through the installed wait gate. Rust checks the native
active list, inbox, forms and permissions before it submits a continuation.
For an approved alternate route, it selects the model in the existing
session and verifies the selection and account quota before enqueueing.
The native synthetic inbox item carries the durable request identity through
to transcript reconciliation.

After a restart, ZCode recovery also reads the newest durable native error
receipt without starting its transport. It must belong to a root session and
the exact latest user message, with no newer progress, successful answer,
pending input, or user cancellation. A flattened task-index `completed` label
does not override this evidence; a confirmed current error is shown as an error.
Missing schema or ambiguous evidence never authorizes a retry. Native
`retryable=false`, unknown retryability, and human-verification failures remain
blocked with a durable reason and no native send. A client SSH disconnect alone
is not evidence that a server-side turn crashed.

Remote ZCode has one narrower cold-recovery exception: if a
`remote:ssh:` task index still says the root task is running while its newest
durable turn was cancelled, the transport has gone away without a normal
terminal event. ZCode labels that abort `cancelled_by_user` even when the SSH
client died, so the native bit is not treated as a human-stop receipt. In this
tuple Autocontinue resumes the same session once; a durable HumanStopStore
receipt, pending input, or a human-verification gate still blocks it.

When the durable Autopilot policy enables `zcode` or `codex`, the background
48-hour semantic inventory becomes an active Autopilot backlog sweep for only
those enabled harnesses. The LLM classifies each chat, then resumes every
unfinished native session under its original session ID. Planner clusters are
split before dispatch so one chat cannot absorb or disable another. Session
overrides, explicit human-stop fences, cancellations, pending input/permission,
and human-verification gates still block delivery. With Autopilot disabled the
same inventory remains a read-only explicit audit.

## Agent Plugin package

BezHarness ships an [Agent Plugins 1.0](https://agent-plugins.org/) package.
The portable root is `plugin.json`; the existing BezHarness MCP server is
declared in `mcp.json` and uses the same built `dist/` runtime.

Agent Plugins 1.0 does not standardize lifecycle hooks. Codex loads the thin
adapter declared under `extensions.com.openai` from
`com.openai/hooks/hooks.json`; the judge, receipts, NoticePlace choices, and
continuation logic stay in the shared BezHarness runtime. The
`.codex-plugin/plugin.json` file is a thin compatibility manifest for Codex
marketplaces that still discover that location directly.

The launcher contains no credentials. It reuses the existing local OmniRoute
and NoticePlace environment files when present, defaults to the
`autopilot-live` state directory shared with the callback service, and enables
all-session supervision for the installed plugin. Set
`AGENT_HERDER_AUTOPILOT_ALL_SESSIONS=0` in the hook environment to roll back to
the armed-session allowlist.

This is an additive Codex `Stop` hook. Codex still owns the session and its
native continuation mechanism; BezHarness only judges the stop event and
returns a continuation reason when the judge says `continue`.

The standalone hook command remains opt-in per session unless its environment
sets `AGENT_HERDER_AUTOPILOT_ALL_SESSIONS=1`. The installed Agent Plugin launcher
sets that value by default because its intended mode is zero-click supervision
of every Codex session.

After the hook command is available, arm exactly one session with the explicit
local command:

```bash
agent-herder-autopilot-hook --arm-session <codex-session-id>
```

`--help` prints the same arm/configuration surface. The arm record is written
to `armed-sessions.json` beside the receipts and is additive; attempting to
arm a different second session fails closed.

## Install the package command

Build and make the package command available to the Codex process:

```bash
npm run build
npm link
```

Merge [`codex-hooks.json`](./codex-hooks.json) into the existing Codex hook
configuration. This is a merge, not a replacement: retain all existing hooks.

If `hooks/list` or `/hooks` does not list the enabled plugin's Codex
`UserPromptSubmit` callback, install that callback through the supported user
hook configuration:

```bash
node scripts/install-codex-coordination-hook.mjs
```

This preserves existing handlers, hook trust and Stop settings. Review and
trust only the added callback in Codex `/hooks`; the installer never grants
trust automatically. The callback runs in a bounded user systemd scope on
Linux (128/256 MiB memory, no swap, one CPU, 32 tasks, five seconds). It handles
new native prompts so an explicit human continuation can release a previous
manual-stop hold. A plugin-cache refresh alone does not prove that this native
callback runs. Check the real original chat after installation.

The command is:

```text
agent-herder-autopilot-hook
```

Do not install or trust the hook in a live Codex profile until the runtime
operator has explicitly confirmed the judge endpoint/model, Notify producer
token, and Matrix consumer/room policy.

## Runtime configuration

The hook reads one session arm from either:

```text
AGENT_HERDER_AUTOPILOT_SESSION_ID=session-id
```

or a newline-separated / JSON-array file named by
`AGENT_HERDER_AUTOPILOT_ARM_FILE`.

When neither form is supplied, the hook reads
`armed-sessions.json` from the state directory. This is the file written by
`--arm-session`.

It requires these judge settings:

```text
AGENT_HERDER_AUTOPILOT_JUDGE_BASE_URL=https://judge.example/v1
AGENT_HERDER_AUTOPILOT_JUDGE_MODEL=model-name
AGENT_HERDER_AUTOPILOT_JUDGE_TOKEN=...
```

For a direct provider credential already stored on disk, set
`AGENT_HERDER_AUTOPILOT_JUDGE_TOKEN_FILE` instead of copying the secret into
the environment file. Both launchers load public endpoint/model settings from
`~/.config/agent-herder/autopilot.env` and read only the first line of that
credential file inside the hook process.

## All-session mode

The installed Agent Plugin launcher evaluates every Codex session without an
`armed-sessions.json` entry. For a standalone or legacy global Stop hook, enable
the same behavior explicitly in the environment inherited by the hook process:

```text
AGENT_HERDER_AUTOPILOT_ALL_SESSIONS=1
```

Only the exact value `1` enables this mode in the hook runtime. The packaged
launcher supplies `1` when the variable is unset; an explicit value such as `0`
keeps the armed-session allowlist behavior.

The all-session mode keeps the existing safety limits: the per-session
continuation budget (three by default), filesystem locking, and
`session_id`/`turn_id` receipt deduplication remain active; transcript and
choice context stay bounded and secret-redacted; and outbound notifications
still require the explicit Notify recipient and producer credentials. Because
every Codex stop can reach the judge, enable it only in a controlled
environment and unset the variable to return to allowlist-only operation.

The judge receives the official Codex `Stop` payload plus a bounded tail of the
transcript and the last assistant message. It must return one of the strict
JSON decisions described in the prompt:

- `continue` with `nextGoal`: returned as Codex `{decision:"block",reason}`;
- `done` with `summary`: terminal and always emits a completion notice through
  Notice Place (including its configured Telegram fan-out);
- `human` with `title`, `body`, and `severity`: terminal, emits a notice.
- `choice` with 2–4 `{choiceId,label,nextGoal}` options when several safe next
  steps are possible. `nextGoal` stays in the durable registry; only the
  opaque choice identity and user-facing label cross the Notify boundary.

For a `choice` notification, the Telegram body is a bounded Russian context
card. It includes the project, the short session ID, the latest real Codex
`event_msg.user_message`, the latest assistant message, the reason a choice is
needed, and the numbered options. Secret-like values are redacted. The
callback resumes the exact Codex session and then removes the inline keyboard,
leaving a `✓ Выбрано: ...` marker. If the user taps an already-resolved card,
the callback is idempotent and does not send a second turn.

The web dashboard uses the same durable choice registry. Its default inbox
shows only running sessions, sessions waiting for input, and sessions with a
pending autopilot decision; enable **Show completed sessions** in settings to
restore the full list. Pending decisions render as buttons on the bound session
card. Selecting one resumes that exact Codex/Claude Code/OpenCode session through Agent
Resume (or hands it to the Hermes polling plugin), then removes the buttons.
The browser receives only `choiceId` and the user-facing label; `nextGoal`
remains server-side. Clicking the session row opens its available conversation
history in the main panel.

Human and completion notices use the existing `notify.event.v1` producer seam:

```text
NOTIFY_CENTER_EVENT_URL=http://.../v1/events
NOTIFY_CENTER_TOKEN=project-scoped-token
AGENT_HERDER_AUTOPILOT_NOTIFY_RECIPIENT=me
AGENT_HERDER_AUTOPILOT_NOTIFY_PROJECT=agent-herder
AGENT_HERDER_AUTOPILOT_NOTIFY_KIND=notification
```

If the autopilot-specific recipient is omitted, BezHarness uses the shared
`NOTIFY_CENTER_RECIPIENT` from the Notice Place environment.

BezHarness does not call Matrix or Telegram directly. NoticePlace keeps its
configured fan-out, so adding Matrix does not remove existing notification
channels. `202 Accepted` means the event was durably accepted; it is not proof
that a person has seen it.

Receipts and per-session continuation state are stored under
`~/.local/state/agent-herder/autopilot` by default. Override with
`AGENT_HERDER_AUTOPILOT_STATE_DIR`. The Stop-hook process and the HTTP callback
service must use the same explicit directory; the production user unit uses:

```ini
Environment=AGENT_HERDER_AUTOPILOT_STATE_DIR=%h/.local/state/agent-herder/autopilot-live
```

The default continuation budget is three; override with
`AGENT_HERDER_AUTOPILOT_MAX_CONTINUATIONS`.

The hook uses a short-lived filesystem lock and a stable fingerprint for each
Stop iteration. An exact replay does not cause a second judge call or
notification, while a later Stop after a native Codex continuation is judged
again even though Codex intentionally retains the same `turn_id`. The
continuation budget applies to that user turn; after the budget is exhausted,
the judge may still declare `done` or ask the user, but another silent
continuation is not admitted.


## Fleet recovery admission

The production launcher and the supervisor's independent failed-turn retry use
one admission reader for the existing canonical fleet monitor registry. Override
its location with `AGENT_HERDER_FLEET_MONITOR_STATE`. A registered task must be
`active`; paused tasks, completed components awaiting integration, retained
blockers, unknown sessions and unverifiable or older-than-30-minute snapshots
hold automatic work. The existing shared `heavy.admission=DENIED` authority
also holds fresh active tasks without interrupting their active turns. This
reader never clears or copies the owning blocker. Automatic create and rollover
hold because this registry authorizes recovery of existing identities only.
Explicit human-requested controls and active no-message adoption retain their
existing semantics. Holds consume no recovery retry and do not manufacture a
native failure. Every combined planner source must pass the same gate. Nonhuman HTTP resume,
send, recover and fork controls use this gate before native initialization and
immediately before delivery, replacement creation or deferred inbox insertion.

`GET /api/sessions?harness=zcode&quick=1&inventory=1` projects all matching
identities, cwd, activity state/timestamps and available native blocker flags.
It omits titles, messages, raw metadata and blocker prose. Missing native flags
stay unknown; a completed native turn or idle directory entry is not task
completion. The default API response remains unchanged.

Focused admission/inventory verification uses the existing UID safety boundary
with a stricter job scope: RAM192/256MiB soft/hard, swap0, CPU1, Tasks128,
IOWeight10, runtime60s, one Vitest worker, Node heap128MiB, no build or dependency
install. Cache/temp stays under ignored project `.tmp/`, capped16MiB. Measured
focused checks including supervisor bypass coverage used up to243MiB RSS with zero swaps. These test-job limits do
not change service or host ceilings and do not authorize a heavy build.

## Existing ZCode runtime observation

The adapter's observeExistingRuntime(sessionId, cwd) source seam reads a known
session through callIfReady and SDK runtimePolicy=existing-only; it never calls
transport start or initialization. Cold, disconnected, unsupported or malformed
responses remain unavailable. The projection excludes dialogues.

The installed SDK snapshot has activeTurnId, pendingRequestIds, eventSeq and
stateRevision, but does not enumerate all loaded identities or queued/admitted
not-started input. Those counts remain unknown and idleProof is always false.
Permission request counts are not input queue counts. No HTTP endpoint or live
rollout is implied. Safe owner restart requires a reviewed native/SDK contract
for complete loaded-session/generation/queue coverage at a current revision and
an existing supported live controller channel. Directory entries, cached status
and admission receipts cannot prove runtime idle.

The missing SDK/native diagnostic contract must enumerate only already-owned
workspace clients and their actual loaded session IDs; read each live native
controller's current active generation IDs, queued input count, admitted inputs
awaiting generation, pending runtime commands and background work. Include the
SDK process/runtime identity and monotonic revision before and after collection.
If any owned runtime is unavailable, changes during collection, or cannot report
one of those counts, coverage is incomplete and restart admission stays held.
Implement enumeration in the SDK process manager's ownedProcesses/existing
client maps, never its getClient/start path; native loaded state must come from
the native controller rather than session/list storage. The current installed
SDK does not offer this contract, and its stdio-only live controller lacks an
independent supported diagnostic route. Replacing it requires owner review and
a safe handoff/idle window; this source seam does not remove that dependency.

## Shared ZCode native resource budget

The Linux ZCode app-server launch uses the existing transient scope naming and
lifecycle with a mandatory shared SDK/native/MCP descendant budget:
memory high 30 GiB, hard maximum 34 GiB, CPU quota 16 cores, and 4096 tasks.
Swap maximum is temporarily 2 GiB pending the separate reviewed host swapoff
rollout. This supersedes the initial 18/20 GiB candidate.

The 2026-10-08 same-generation measurement recorded 23.87 GiB resident memory,
28.04 GiB lifetime resident peak, 1.047 GiB swap and 2121 tasks. These
measurements describe the whole shared native tree, which is excluded from
the smaller BezHarness supervisor budget.

Before executing the SDK payload, the scope-local guard reads actual
memory.high, memory.max, memory.swap.max, pids.max and cpu.max. Missing or
mismatched memory/task caps, unlimited or excessive CPU quota, and disabled
Linux isolation refuse launch. The guarded profile rejects caller overrides;
unsupported systemd resource properties cannot fall back to an unbounded
native process. Other adapters retain their existing launch behavior.

Finite scope caps and source validation do not grant workload admission or
prove host reserves. Current-generation live limits are managed separately;
publishing this source does not restart, replace, or resize an existing scope.
A future SDK launch still needs native consumer acceptance of this guard.

## Original task completion after migration

A newer session with the same harness, cwd and title does not complete an
original task. Each original and replacement keeps its own semantic evidence;
the owning task contract must include the requested consumer result and any
remaining checkpoint or blocker. Native turn completion, idle status, queued
or ADMITTED receipts, deletion and explicit forgetting are lifecycle signals,
not evidence of task completion. Paused or forgotten sessions remain
unverified and receive no automatic native action from inventory assessment.

Evidence version 3 refreshes persisted verdicts that could have been derived
from title matching or lifecycle exclusion. This source change does not
activate or widen recovery authority.

The verified 2026-10-08 installed stop-hook and unfinished-session judges both
use `glm-5.3-flash`, OpenAI-compatible protocol, through
`https://api.z.ai/api/coding/paas/v4`. Persisted settings are in the configured
`autopilot-live/session-autostart.json`. A future MiniMax route is a separate
planned configuration change; this repair does not select it.

## Resume API admission receipts

A resume request with a message returns after native admission rather than
waiting for the generation to finish. Codex receipts include the exact native
`turnId`, `admitted: true`, and the caller's `inputId` when supplied; these
fields do not indicate task completion.

Actors may supply a stable `inputId` to `POST /api/sessions/codex/{id}/resume`.
Retrying that same operation uses the existing durable delivery receipt and
does not repeat native admission. A distinct continuation after a new failure
uses a distinct operation ID, even when its message text is identical.
No implicit 24-hour message-hash dedupe is introduced for legacy requests.
A timeout, disconnect, or unverifiable turn ID returns
`admissionUnknown/nonRetryable` to the caller for reconciliation. Automatic
technical recovery keeps the continuation eligible and passes it through the
normal harness delivery path. HumanStop is the only manual stop for that
recovery cycle.


## Independent pages and idle-context maintenance

Autopilot and Autocontinue have separate settings pages. Each page lists harnesses
with its own switches and explicitly marks unavailable mechanisms. Semantic
Autopilot does not require the Autocontinue switch: it selects and executes the
next authorized useful step in the original session. A choice judge can supply
`recommendedChoiceId` for human-silence timeout; null means the decision actually
requires human authority/input. Multiple implementation approaches do not by
themselves require another approval.

Autocompact is maintenance on the Autocontinue page, independently configurable.
It uses the native ZCode `session/compact` capability without a task prompt or
replacement session. Automatic eligibility requires a quiet, warm large context
and resumption interest: a native pin, or a current unfinished inventory verdict,
with either Autopilot or Autocontinue enabled. The independent thresholds default
to **35% of the native model context window** and **5 real human messages**.
Both are configurable; generated continuation prompts and synthetic/model-only
messages do not count toward human engagement. Native SQLite turn receipts are
used when the live snapshot omits terminal event history. Human stops, pending input,
permissions and active turns postpone it. Admission is durable and handled by
the normal harness delivery path. Unknown admission remains eligible for
automatic technical continuation. Completion is confirmed by a smaller observed
native context, rather than the acknowledgement alone.

The start target subtracts the measured recent maximum compact duration (at
least 60 seconds), a 30-second finish margin and one 15-second poll from the cache
window. Z.AI [cache documentation](https://docs.z.ai/guides/capabilities/cache)
publishes no fixed TTL: the 300-second default for GLM is an editable scheduling
estimate, **not a verified five-minute retention guarantee**. Exact model/harness
`AGENT_HERDER_CACHE_TTL_MINUTES` overrides take precedence. Compaction consumes
model tokens; it is not a keepalive or a guarantee of the next request's cache hit.

The old fleet Codex campaign registry is not ZCode task authorization; native
ZCode work retains its existing mandatory systemd descendant budget. Its
same-session Autopilot admission is independent of that historical registry.
Automatic compact failures use the existing Notice Place incident sink. A native
failed compact turn settles its own operation immediately and records the native
failure detail as the cause; the 15-minute confirmation window remains only for an
outcome the harness never reports, and the notice names the known cause instead of
claiming the result was merely unconfirmed.
## Human questions, answers and one resume per answer

A `human` judge decision and a `choice` decision are both real questions, not
dead ends. The judge binds one durable Human Request to the exact native
session and puts its `human_request_id` on the NoticePlace card, so the
existing answer path resumes that one session.

```text
POST /api/autopilot/sessions/{harness}/{sessionId}   {"enabled":true,"cwd":"/abs/cwd"}
```

The per-session switch above is enough to activate one exact session while the
global policy still selects other harnesses. It is written into the shared
state directory, so the daemon, the Stop hook and the runner all read it.

An answer is admitted exactly once:

- `HumanRequestRegistry.admitResume` returns the admission receipt. Only
  `admitted: true` may invoke the resume transport, and it must use the
  returned `idempotencyKey`. Every replay returns the same attempt, key and
  canonical admitted answer.
- A bounded persisted lease transfers observation after expiry: the same
  attempt and key may read the durable provider receipt. An unknown or missing
  admission receipt never permits another transport invocation.
- A definite `agent-resume:native-unavailable` rejection before admission
  returns HTTP `502` with `status: "resume_failed"`, `continuation: "resume"`,
  `reason: "agent-resume:native-unavailable"` and `retry: true`. Notice may retry
  the same `request_id` and canonical `result_ref` after recovery. Re-admission
  is atomic and keeps the original attempt, key and answer time. A different
  result reference or an ambiguous/admitted failure returns `retry: false`.
  An old unavailable query receipt cannot reopen a live restored admission.
- The stable key travels to the deduplicating native ingress as `inputId`, so
  a takeover cannot deliver the answer to the session twice.
- The answer carries `human_requested_at`, the instant it was admitted. An
  explicit human stop newer than that instant keeps the session held; the
  answer is never replaced by a bare "human requested" flag.

A pending Human Request or a pending choice is a durable fence. The launcher,
the Stop hook and the runner all defer that exact session until the answer is
applied. A deferral never deletes accepted or recovery state and never pauses
another session.

## One Autopilot state directory

The daemon, the Stop hook and the runner resolve one directory:

```text
AGENT_HERDER_AUTOPILOT_STATE_DIR=/home/user/.local/state/agent-herder/autopilot-live
AGENT_HERDER_HUMAN_REQUEST_STORE=/home/user/.local/state/agent-herder/autopilot-live/human-requests.json
AGENT_HERDER_LEGACY_AUTOPILOT_STATE_DIR=/home/user/.local/state/agent-herder/autopilot
```

Without an explicit pin, the default is `~/.local/state/agent-herder/autopilot-live`,
and pre-seam state is adopted once, exclusively and atomically. The receipt store
and the armed-session set are adopted as well: they hold the terminal decision
deduplication, the pending notice outbox and the hook admission list. When both
directories are populated, only `choices.json` and `human-requests.json` are
merged, by verified `requestId`: the canonical record wins and a legacy-only
record is appended, with the previous canonical file kept as
`<file>.pre-merge`. An unrecognized shape is never rewritten. Set
`AGENT_HERDER_LEGACY_AUTOPILOT_STATE_DIR` to merge two populated directories
explicitly; with only the canonical directory pinned, nothing is adopted.

## One question path: BezHarness binds, Notice shows, BezHarness resumes

There is exactly one card per question, and it always lives in the dedicated
Notice human-request intake. BezHarness sends **no** generic `/v1/events`
question card. Two callers may create the binding:

- a plugin or agent through `human_request_create`;
- BezHarness itself, when the judge decides a human decision is required. It builds
  the same binding and posts exactly one envelope to the **protected AskHuman
  producer**, read at runtime from `~/.config/ask-human/env` (override with
  `ASK_HUMAN_ENV_FILE`): `ASK_HUMAN_URL`, `ASK_HUMAN_ALLOWED_ACTORS`,
  `NOTIFY_CENTER_PROJECT` and its own token. That is the same producer, project
  and actor scope the phone-facing stdio uses, so a Judge question is visible
  and answerable in the same place as an ordinary one. BezHarness's own
  `/v1/events` intake keeps its `agent-herder` project and is never used for a
  question; no token value is copied or logged, and the startup line reports
  only `project`, endpoint, actor count and source:

```json
{
  "schema": "ask_human.request.v1",
  "request_id": "…",
  "project": "…",
  "recipient": "…",
  "mode": "question",
  "message": "…",
  "kind": "user",
  "native_target": { "harness": "opencode", "session_id": "ses_…", "cwd": "/workspace/incident" },
  "allowed_actors": ["…"]
}
```

The request id is BezHarness's canonical key and is sent as the `Idempotency-Key`
header, so a retry updates the same question instead of creating a second card.

A deployment without an AskHuman config falls back to BezHarness's own notification
producer, and the fallback is reported explicitly; it is the last resort, not
the default, because a question must land in the scope where the human looks.
If the intake is not configured, no request is created at all: a notification
alone must never leave a request pending behind a question nobody can answer.


There is exactly one question card. BezHarness never sends a generic event
card for a human question: it creates the durable request and returns the
binding that Notice needs for its own Ask card.

```text
1. MCP human_request_create {kind, harness, sessionId, cwd?, message, choices?}
   or POST /internal/human-requests {kind, harness, session_id, cwd, message, choices?}
2. Notice: POST /v1/human-requests   (once, with the binding below)
3. Answer -> BezHarness human_request_resolve, or
            POST /internal/human-requests/ask-user-completion
```

The binding returned by step 1:

```json
{
  "request_id": "…",
  "native_target": { "harness": "opencode", "session_id": "ses_…", "cwd": "/workspace/incident" },
  "dedup_key": "human-request:…",
  "kind": "user",
  "question": { "message": "…", "choices": [{ "choice_id": "continue", "label": "…" }] },
  "answer": { "mcp_tool": "human_request_resolve", "completion_path": "/internal/human-requests/ask-user-completion" }
}
```

The internal endpoint verifies the exact native session (id plus canonical
workspace) before binding and answers `404` for a missing or foreign session.
The source session, the message and the choices therefore land in the same
Notice question row, and the answer of that row resumes the exact bound session
once. Calling both create paths for one question is the only way to get two
cards.

`message` is optional. Without it the request is metadata-only and creates no
Notice question, so existing metadata-only and `secret` callers keep working.

What the resumed turn receives is derived from the durable record, never from
the caller, so a conflicting repeat cannot substitute its own instruction:

```text
Human Request <request_id> is answered; continue the same task on this exact session.
Read the canonical answer with noticeplace_question_result(request_id="<request_id>") and apply it.
Answer reference: <canonical result_ref>. Do not invent an answer and do not start a different task.
```

A `secret` request stays opaque: its continuation names only the secret
reference and never the answer itself. The answer source is a durable
discriminator, not a guess: only a request created through the question-binding
seam has a Notice question row. A metadata-only request (the generic judge
decision, a legacy caller) resumes with an instruction to use the human message
in the session and never points at `noticeplace_question_result`.

An expired or withdrawn question is cancelled through the supported path:

```text
POST /internal/human-requests/cancel {request_id, reason?}
```

Cancellation is terminal, resumes nothing and lifts the pending-question gate,
so an ordinary bound question can never hold its session forever.

A NoticePlace consumer that launches work for a project reads
`GET /api/automation/launch-policy` and uses `projectRoutes[project]` when the
project is configured there:

```json
{ "kind": "launch", "harness": "opencode", "model": "omniroute/minimax-combo-m3.1", "mode": "create" }
```

Documented presets (`PROJECT_ROUTE_PRESETS`, applied only when an operator saves
them) use the verified real roots and the identifiers real cards carry:

```json
"/home/roomhacker/PycharmProjects/TelegramAuto": {
  "harnesses": ["opencode", "zcode"],
  "aliases": ["tg-commentator", "autotelegramviews", "canonicalTelegramAuto"]
},
"/home/roomhacker/PycharmProjects/AutoFindClient": { "harnesses": ["codex", "zcode", "opencode"] }
```

Aliases and canonical paths match case-insensitively. A project without a
declared alias is never bound to a route, and no other service is mapped without
a confirmed match.

`kind: "unconfigured"` means the project keeps the default incident runtime
(OpenCode with `omniroute/minimax-combo-m3.1`); `kind:
"exhausted"` with reason `accepted` or `admission_unknown` means an executor
already exists or may exist and no fallback is allowed.

## One project launch consumer

`POST /api/automation/project-launch` is the only place a project launch runs.
A Notice consumer must call it instead of choosing a harness on its own.

```json
POST /api/automation/project-launch
{ "project": "tg-commentator", "cwd": "/abs/workspace", "message": "…", "operation_id": "…" }
```

```json
200 {
  "operation_id": "…",
  "project": "/home/roomhacker/PycharmProjects/TelegramAuto",
  "outcome": "accepted",
  "selected_harness": "zcode",
  "model": "account:zai-individual-coding-plan/GLM-5.3-Flash$high",
  "mode": "create",
  "session_id": "zcode-1",
  "routing_reason": "OpenCode не запустилась до подтверждения приёма: quota exhausted. Выбираем следующую среду маршрута. Среда ZCode приняла запуск.",
  "attempts": [{ "harness": "opencode", "outcome": "pre_admission_rejected", "input_id": "herder-launch:opencode:…" }]
}
```

- `attempts` is the durable ordered log at
  `project-launch-attempts.json` in the Autopilot state directory. It is the
  authority: a repeated `operation_id` is answered from that log and touches no
  harness again. It is keyed by the configured route key, so an alias, a path
  spelling or a case variant of the same project share one authority.
- Each attempt is **reserved durably before the native call** and completed
  after it, keeping the complete `NamedSessionResult`, including `turnId`,
  admission flags, pending state and delivery. First response and replay use
  one projector; actual launch mode follows native `created`. Legacy attempt
  records retain their known receipt fields. The reservation is exclusive under one lock and returns
  `{claimed, record}`: only the claiming caller may call the native writer.
  OpenCode has no native input-id deduplication, so this durable claim is the
  only thing preventing a second POST; Codex and ZCode additionally deduplicate
  natively. A concurrent or restarted caller gets `outcome: "in_flight"` with a
  visible reason and no native call.
- A configured project is authoritative: its route decides the harness, the
  model and the workspace. `harness` and `model` from a caller profile are
  ignored for that project and reported as overridden in `routing_reason`; the
  profile applies only to a project without a route.
- Only a definite pre-admission rejection (`pre_admission_rejected`,
  `quota_exhausted` or `unavailable`) advances to the next harness of the route.
- For an explicit project route selecting OpenCode and exact model
  `minimax-coding-plan/MiniMax-M3.1-Flash`, the production named runner
  performs one minimal direct MiniMax probe before creating or messaging a
  session. It reuses the protected `MINIMAX_API_KEY` already loaded by the
  service and the existing direct Anthropic endpoint. Timeout is five seconds,
  response is bounded to 16 KiB, concurrent probes coalesce, and the cache lasts
  at most 30 seconds. Only the verified subscription quota code `4292056`
  (HTTP 429 with native code `2056`) records `quota_exhausted` /
  `not_attempted` and advances the configured route. Missing auth, generic rate
  limits and uncertain probes keep the explicit OpenCode policy. Unconfigured
  defaults do not probe or change provider. Accepted or unknown business input
  never falls back based on a later model failure.
- For new-session route selection, `accepted`, `admission_unknown` and
  `human_hold` stop that launch chain. This rule belongs to business-input
  admission. Native technical recovery uses the separate invariant
  `technical_error -> continue`, and a pending human answer or HumanStop is
  handled by its own recovery gate.
- `mode: "handoff_required"` means the project already has a live session on
  another harness. The caller must use the existing context-preserving handoff;
  BezHarness does not clone a running session.
- `409` with `outcome: "no_harness"` means the route cannot launch: no allowed
  runtime, no route entry left, or an explicit harness outside the route.

The human composer sends OpenCode queue delivery through native
`/prompt_async`; its successful receipt marks input admitted while the model
may still be running. The durable message job records admission, not model
completion. Clearing a route model override deletes its key and inherits the
global model; removing a route harness deletes that harness's override too.

## Learned user style and next-request prediction

The Stop judge and both batch-planner protocols receive a compact `user_style`
profile and predict `predicted_user_request`: what this user would likely ask
next in the current task. The prediction informs `nextGoal`/`handoff`; existing
scope, human Stop, pending decisions and verified completion still apply.

The profile is shared between projects within the same BezHarness OS account and
configured autopilot state directory: `user-style.json` next to `sessions.json`.
It is local to that instance; this does not synchronize profiles between hosts
or users. It begins empty. Human messages update a consolidated summary through
the existing judge response, without a separate LLM call or background job.
The summary describes communication, corrections and task preferences, rather
than retaining project facts or raw transcripts. New explicit corrections take
precedence over older inferences. The shared summary is capped at 2400 characters;
each learning request has at most eight human messages of 1200 characters.

The file uses mode0600, bounded hashes for repeated/generated inputs and atomic
writes under a cross-process lock. Stale concurrent summaries cannot overwrite
a newer revision. Known generated continuations, tools and assistant messages
are excluded from learning. Existing secret redaction applies to observations
and summaries. A cache error is logged and leaves the original task decision
usable; an invalid cache is preserved. To inspect/reset it, read/remove only
this file while automation is idle. It does not change session policies or
receipts. Mutable style data is sent separately from the cacheable system prompt.

Focused validation uses one Vitest worker and finite CPU/RAM/task ceilings.
Rolldown needs `ROLLDOWN_WORKER_THREADS=2 ROLLDOWN_MAX_BLOCKING_THREADS=2` on
large-core hosts; `RAYON_NUM_THREADS=2` alone does not bound its Tokio workers.

## Provider errors and the scope of fallback

`JudgeRequestError.diagnostic` records the actual model, provider endpoint
(origin/path only), operation, elapsed milliseconds and failure stage (waiting
for headers or reading a body). Available HTTP status, native error code and
message, request ID and Retry-After are retained. Timeouts without headers carry
no invented HTTP429 or quota verdict. HTTP429 alone means rate limiting;
provider-specific quota codes distinguish subscription exhaustion from request
frequency or overload. Error-body reads are bounded to8KiB, secret-redacted and
limited by the existing request deadline. Request prompts/bodies and auth headers
are excluded. Both OpenAI and Anthropic judges use the same diagnostics, including
Anthropic error events inside an HTTP200 stream. Existing semantic JSON-repair
classification and bounded429/5xx planner retry remain intact.

The current direct judge route and project execution routes are different
settings. `autopilot.env` and `session-autostart.json` select GLM5.3Flash directly
for Stop and inventory judges. The configured TelegramAuto execution route is
OpenCode/MiniMax followed by ZCode/GLM after a definite pre-admission rejection
(including the verified MiniMax quota2056); this does not configure a fallback
for the judge. This diagnostic change does not switch providers, extend timeouts,
add retries, or replay an admitted native task.

Official code references:
- https://docs.z.ai/api-reference/api-code
- https://platform.minimax.io/docs/api-reference/errorcode

## Nonblocking Stop processing

Installed Stop hooks submit `/api/autopilot/stop` and release the native turn.
The notification has a 1200ms HTTP deadline and never falls back to local LLM
execution. BezHarness owns the bounded serial queue (32 pending) in its existing
job registry; `/api/jobs/:id` exposes the result and provider diagnostics.
Duplicate native turn identities return the existing job. Interrupted jobs are
retained without automatic replay after restart.

The worker reads the exact native session and checks opt-in, human Stop and
pending questions before judging and before delivery. A changed transcript,
running turn, cancellation or new human hold suppresses stale continuation.
The existing native resume transport receives a stable input identity for that
same session; batch semantic admission is fenced while its Stop job is pending.
Hermes consumes the finished job through its supported plugin context. No
detached judge process or new scheduler is started.

Acceptance: the actual Codex hook exited with `{}` in936ms while the real
configured GLM judge was still running; its isolated background job completed
after22.18s. Focused tests cover immediate acknowledgement, duplicate handling,
same-session delivery and Stop/new-message/opt-out/cancellation fencing.
GLM5.3/5.3Flash force thinking; disabling thinking is not a supported latency fix:
https://docs.z.ai/guides/capabilities/thinking-mode .

Native acceptance follow-up: resolve a Stop target through `getSession(id)`
and verify its cwd; never enumerate all native sessions for a known identity.
The process-owned background judge has a90s inference deadline, independent of
the1200ms notification deadline (legacy direct library judge defaults to35s).
The first real native canary exposed both a36.7s inventory scan and a35s GLM
headers timeout. These are distinct from hook latency (actual521ms) and HTTP429.

A semantic Stop continuation carries internal `automationPurpose: autopilot`
through both supervisor admission checks. The historical Codex campaign registry
still governs every registered session and ordinary automatic recovery. Its
absence of a new opted-in Stop session is not a recovery prohibition for that
new session. Explicit fleet resource DENIED, unreadable/malformed registry,
campaign session holds, native limits and human fences still reject delivery.
No registry entry or hold is removed; external message APIs do not set this
internal purpose.
