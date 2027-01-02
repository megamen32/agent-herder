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
  nothing goes out twice per channel and device. A send is claimed before it
  goes out and given back if it fails, so the next look retries it.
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
Before publishing an otherwise eligible turn, the HTTP shell checks the
canonical wait authority for that session. An active wait or stop suppresses
the notice; an unavailable authority is logged and does not stop notices.

- Title = the session's title, text = the first line of its last answer;
  ended by an error: «Закончилась с ошибкой: …».
- Never for a session the owner stopped, an agent's session, a turn that ended
  before herder started, or an instance in `finished_without` (default
  `["claude-web"]`: the Claude app notifies by itself).
- The id is `finished:<session>:<turn>`, so one turn gives one notice.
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

## Standing cost (`human_questions/shared.rs`, `human_questions/forms.rs`)

The notice loop looks every 20 s. One question snapshot is shared between the
loop and open pages: a snapshot younger than 15 s is handed out as it is, and
an answer forgets it so the page never shows a question just answered
(`shared.rs`, test `an_idle_minute_reads_the_sources_far_less_often`: 7 looks
of an idle minute, at most 4 source reads). On each source read, OpenCode asks
for forms only in folders with running sessions and stops paging as soon as
those sessions are found (#2024, test `only_folders_of_running_sessions_are_asked`).
Forms are read fresh in those folders: a running session can open a question
without a change to its update stamp.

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
  `fanout::plan`, claims each send per device, gives it back on failure.
  A question also passes the device's own memory (asked after the device
  subscribed, not heard before), so an upgrade or restart repeats nothing.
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
and none for a waiting, agent's, unknown, stopped or old one; an answer closes
the others; a refused or admitted option stays open until confirmed and is
delivered only once; a proved before-send rejection unlocks the other
option without repeating the rejected key; a restart repeats nothing; a
failing device holds up only itself.

## Left

- An index that lags may give the answer before the last one as the line of an
  end notice.

The session list is read at most once a minute, or at once for a question not
seen before. An end without a line of its own asks the session once for its
last answer.
