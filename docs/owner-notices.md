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
- The id is `finished:<session>:<turn>`, so one turn gives one notice.
- The end of an unknown session never rings; it stands on the page under
  «Другие сессии».
- Optional extra `{summary, options:[{label, text}]}` from the thread
  «Подсказывать, как продолжить сессию»: the summary replaces the line, the
  options stand on the page. Without it the notice goes out plain; it never
  waits longer than `extra_wait_seconds` (default 0). A chosen option comes
  out of `Store::choose` once, to be delivered with `deliver_message` into the
  session as the owner's message.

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

## Standing cost (`look.rs`)

The notice loop looks every 20 s. One snapshot is shared between the loop and
open pages (a page takes a snapshot younger than 15 s). A look rereads only the
folders whose sessions moved since the last look, with a full look every
5 minutes. Test `an_idle_minute_costs_few_requests`: an idle minute with 14
folders and 5 listing pages drops from 57 requests to 15.

## Status

The core (types, store, decisions, fan-out, page, look planner) is in place
with table tests. Still to wire in `herder-http`: the Web Push channel adapter
over `panel/human_question_push`, the feed of session views into
`owner_session_finished`, the settings and page endpoints and UI, and the
look planner inside `human_questions::pending`.
