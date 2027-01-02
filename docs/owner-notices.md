# Owner notices: one source, many channels

Agents' questions reach the owner's phone and computer, and when a session the
owner started ends, a notice comes too. Web Push is the base channel, Telegram
an addition for whoever wants it.

Code: `crates/herder/src/application/owner_notices/`. The source knows nothing
of its channels and names no harness.

## A notice

`{id, kind: question | finished, session, title, text, address, at, state:
open | answered | closed, whose, project, ring_at, options, chosen}`

- Kept on disk in one JSON file (`store.rs`), written through a temp file,
  `fsync` and a rename; it survives a restart.
- Each channel remembers what it sent per device (`ring` and `close` keys), so
  nothing goes out twice per channel and device. A Web Push send is claimed
  before the POST. A definite rejection can be retried; a lost receipt keeps
  the claim because there is no provider read-back and retrying could ring twice.
- `ring_at: None` means the notice only stands on the page.
- `project` and `at` tell apart chats with the same name.
- Settled notices are forgotten after 7 days; open ones are kept.

## Whose question rings (`ring.rs`)

| Session | Rings |
| --- | --- |
| started by the owner | at once |
| unknown | at once, once, marked «Чья сессия, неизвестно»; buttons «Моя» / «Не моя»; after «Не моя» never again (`Store::silence`) |
| an agent's, lead known | after `agent_minutes` (default 60), if still open |
| a shared item's (`goal_list`), the coordinator hears of it first | after `agent_minutes`, if still open |
| herder's reminder of a put-off item (`remind: true`) | at once |
| an agent's, lead unknown | never; stands on the page |
| a child of a workflow or the hand-out | never at once; as an agent's |

## End of a session (`finished.rs`, `owner_session_finished`)

A turn of a session ended and it is quiet for `quiet_minutes` (default 3),
with no further turn, no open question, no unfinished children or waits.

- Title = the session's title, text = the first line of its last answer;
  ended by an error: «Закончилась с ошибкой: …».
- Never for a session the owner stopped, an agent's session, a turn that ended
  before herder started, or an instance in `finished_without` (default
  `["claude-web"]`: the Claude app notifies by itself).
- The id is `finished:<session>:<turn>`. The source uses the native turn ID
  where present, falling back to the observed activity time; existing notices
  keyed by time still count. A due end rechecks activity and canonical waits
  with its owner; a proven active wait, new turn or stop suppresses the notice.
  If that read is unavailable, the loop logs a warning and uses the last observation.
- The end of an unknown session never rings; it stands on the page under
  «Другие сессии».
- Optional extra `{summary, options:[{label, text}]}` from the thread
  «Подсказывать, как продолжить сессию»: the summary replaces the line, the
  options stand on the page. Without it the notice goes out plain; it never
  waits longer than `extra_wait_seconds` (default 0). The first tap reserves
  the option on disk. A successful send response can mean only admission.
  The notice closes only when the durable receipt for that session and
  request key confirms delivery. «Проверить доставку» checks the receipt
  before resubmitting and sends the same option only if the key is still unused.
  A terminal failure shows its reason. A rejection with durable proof that
  nothing was sent releases the reservation so the owner can select another
  option; the rejected key is never submitted again. If a turn already took
  the input and then failed, the reservation is kept: open the session to
  inspect the result rather than resending from the notice.

## Channels (`fanout.rs`)

A channel implements `Channel { name, devices, send }`. Every subscribed device
of every channel that is on gets every notice that rings. When a notice is
answered on one device, every device it rang on gets a `Close`; the service
worker removes it as far as the browser allows, and at the latest a tap says
«Уже отвечено». A channel that fails holds up only itself.

## The page «Вопросы» (`page`)

Open questions on top (oldest first), then «Закончили» of the last 24 hours
(newest first, with options and a link into the session), then «Другие
сессии».

## Settings (`model.rs`, `Settings::parse`)

Read on every look, no restart needed; broken text gives the defaults.

| Field | Default | On the page |
| --- | --- | --- |
| `questions` | true | Присылать вопросы |
| `finished` | true | Присылать, когда сессия закончила |
| `agent_minutes` | 60 | Через сколько минут звонить о вопросе агента |
| `quiet_minutes` | 3 | Сколько минут тишины считать концом |
| `finished_without` | `["claude-web"]` | Где не сообщать о конце |
| `channels` | all on | Какие каналы включены |
| `extra_wait_seconds` | 0 | Сколько ждать подсказку, как продолжить |

## Standing cost (`look.rs`, `human_questions/shared.rs`)

The notice loop looks every 20 s. The loop and open pages share one
snapshot and coalesce concurrent refreshes. The loop accepts a result up to
15 s old, the page up to 45 s. A reply still resolves against the live
source; an answered question leaves the shared snapshot immediately.

For OpenCode, each source reads active IDs and the newest session page.
It only reads further pages to place unknown active IDs or on the five-minute
full look. `look::plan` rereads form lists only for new or changed directories
(the fingerprint contains every active session ID and revision). Failures
are reported as partial and attempted again; an inactive session drops out
without a form request. A form created without a revision change appears on
the next full look. The idle-minute binary test replays seven independent
looks for the baseline (7 activity reads + 14 session pages + 14 form reads),
then runs the real loop plus page refreshes for a minute. It asserts 2–4
incremental session pages and zero form reads after warm-up. The separate
finished-session listing (60-second cache) uses the owner-scoped active
registration and completeness checks; the raw active IDs from the question
scan do not replace that authority check. The initial and minute-boundary
listing can add up to two activity reads, two listing pages, and four
per-session metadata probes for the two fake sessions. The test counts these
separately and requires the measured total to stay below half the baseline.
It counts requests on the isolated fake, not on production.

For shared items `goal_list {itemQuestions:true}` lists just questions, not
the goal board or hand-out model state. Topics are folded again only after
the file changes or at the five-minute full look. An item uses its short title
or first nonempty line of text, capped at 120 characters.

## In herder-http

- `panel/owner_notices.rs`: the `Notices` shell. `look` takes the question
  snapshot and the session listing (with the owner's «Моя» / «Не моя» labels
  applied), publishes question notices (`ring::question_ring`), settles the
  ones gone from a source that answered, and feeds every session row to
  `finished::owner_session_finished`. Settings are read from
  `owner-notices-settings.json` on every look.
- `panel/owner_notices/views.rs`: pure projections of rows into
  `SessionView` and `QuestionFacts` (table tests). A session is named by a
  token, `s` + hex of `[host, harness, id]`, safe as a push id and decodable
  for `deliver_message`.
- `panel/human_question_push/channel.rs`: the Web Push channel. It plans with
  `fanout::plan`, claims each send per device and gives it back on a definite rejection.
  A question also passes Web Push's existing subscription baseline and device
  memory (asked after the device subscribed, not heard before). That rule is
  channel-local: it does not prevent the source from recording the notice.
  An answer sends `{"kind":"close","id"}`; the service worker closes the shown
  notice, and a later tap opens the page, which says «Уже отвечено».
  Apple devices get no close message: Safari takes the permission away after a
  few pushes that show nothing.
- Files: `AGENT_HERDER_OWNER_NOTICES_DIR`, else `AGENT_HERDER_WEB_PUSH_DIR`:
  `owner-notices.json` (notices and sends) and `owner-notices-settings.json`.

### HTTP (owner only, inside the cabinet)

| Route | What |
| --- | --- |
| `GET /api/owner-notices` | `questions`, `finished` (24 h), `other`, each with `target` {hostId, harness, sessionId}; `settings` |
| `GET/POST /api/owner-notices/settings` | the settings above |
| `POST /api/owner-notices/silence` {id} | «Не моя»: that session is silent for good |
| `POST /api/owner-notices/choose` {id, index} | delivers the option once with `deliver_message`, request key `id:index` |
| `POST /api/owner-notices/extra` {hostId, harness, sessionId, summary?, options} | from «Подсказывать, как продолжить сессию»; kept in memory until the end notice goes out |

### Page

«Вопросы» shows open questions, then «Чья сессия, неизвестно» with «Моя» /
«Не моя» (stored as the session's label, as in the session list), then
«Закончили» of the last 24 hours with the options and a link into the session,
then «Другие сессии». The settings page has the section «Уведомления».

## Tests at the outer boundary

`panel/human_question_push/notice_tests.rs`: the real Web Push channel
against a fake push service that decrypts every message, the notice routes
behind a real listener, a fake owner that resolves a session and records
deliveries. It checks: the owner's question rings once at once on every
device; an unknown one once with the mark and never after «Не моя»; an
agent's only after `agent_minutes`; one end notice for the owner's session
and none for an agent's, unknown, stopped or old one; an answer closes the
others; a chosen option is delivered once; a restart repeats nothing; a
failing device holds up only itself.

## Left

- Call the folder planner inside the OpenCode source read.
- `waiting` of a session view is read from a `waiting` field of the row; no
  owner fills it yet.
- An index that lags may give the answer before the last one as the line of an
  end notice.

The session list is read at most once a minute, or at once for a question not
seen before. An end without a line of its own asks the session once for its
last answer.
