# ChatGPT harness

> **Historical TypeScript setup.** The `CDP_CHAT_DRIVER_MODULE` examples below describe the driver setup retired in [PR #662](https://github.com/megamen32/agent-herder/pull/662). For the current ChatGPT adapter, see [Native browser routes](browser-chat-adapters.md#native-browser-routes).

The `chatgpt` harness turns ChatGPT chats into BezHarness sessions. A
session is one chat in the one ChatGPT page the driver owns: the sidebar is
the session list, a message is a chat message, and the model picker of the
page is the model switch.

The harness is available when a ChatGPT driver is configured. BezHarness
loads it through the same module seam the CDP chat capability uses:

```bash
export CDP_CHAT_DRIVER_MODULE=/absolute/path/to/chatgpt-cdp-mcp/dist/herder-driver.js
```

The module must export `createCdpChatDriver()`. The
[chatgpt-cdp-mcp](https://github.com/megamen32/chatgpt-cdp-mcp) project ships
one that talks to the user's own Chrome over the browser DevTools WebSocket:
no BrowserClaw, no launchd unit, no OS automation. The bundled BrowserClaw
driver exposes the same harness seam.

## Sessions

| Action | Result |
| --- | --- |
| `list_agents({ harness: "chatgpt" })` | Every visible chat of the owned page, with its title, working state and recency. |
| `create_session({ harness: "chatgpt", name, cwd })` | Creates one disposable chat and returns it as a session. |
| `new_or_resume({ harness: "chatgpt", name, cwd, message })` | Reuses the chat with that title, or creates one, then delivers the message. |
| `send_message({ harness: "chatgpt", sessionId, message })` | Sends one message into that chat. `queue: true` returns without waiting for the answer. |
| `list_models({ harness: "chatgpt" })` | The models the page's own model picker currently offers. |
| `change_model({ harness: "chatgpt", sessionId, model })` | Selects one of those models through the page's own picker. |

A ChatGPT chat is identified by its chat id. `create_session` and
`new_or_resume` use the chat title as the session name, so a chat and a
session with the same name are the same thing.

## Scheduled messages

Use the [workflow migration](cadence-scheduler.md) with the registered ChatGPT owner.


## Boundaries

- The harness owns one page. `create_session` and `send_message` can navigate
  that page, and the page must be on the machine that runs the driver: a
  Herder process on another host cannot reach a local Chrome DevTools port.
- The chat is the session. There is no separate native thread, so the
  harness exposes no cancel, no detach, no fork and no subagents.
- `edit_message` and the task controls of the driver stay unavailable unless
  the concrete driver implements them.
- Model names come from the page. They change with the account and with the
  product, so `list_models` is the only trustworthy source.

## Tab limit

A ChatGPT profile holds at most 8 ChatGPT tabs. When `session_create` finds
the profile full, the native adapter fails open instead of refusing:

1. It closes its own oldest tab that is safe to lose: an empty or orphaned
   home tab, or a conversation whose final answer Herder already read. An
   expired lease does not protect a tab.
2. If every remaining tab is leased or still answering, it polls for up to
   60 seconds.
3. Otherwise nothing was sent and the reply carries `human_request` with the
   oldest blocking Herder tab, so the owner decides. After «Да» close
   `oldest_tab` and call `session_create` again with a new `request_key`.

Tabs the owner opened by hand are never closed. A finished conversation
releases its cached reader lease, so it does not hold a slot after the
session ended.

## Engineering checks

```sh
npx tsc --noEmit --pretty false
npx vitest run tests/chatgpt-adapter.test.ts
```

## Чаты и Dots, которые herder не создавал

- Скрипт страницы `assets/chatgpt-network.js` читает копии списков, которые сайт грузит сам: боковую панель
  (`GET /backend-api/conversations`, `/pins`) и список Dots (`GET /backend-api/tbo`). Наружу уходят только id, заголовок и
  время (событие `chats`). Своих запросов нет, вкладки ради списка не открываются. Это накопленный список, а не
  подтверждение полноты аккаунта: старый чат появится только после того, как сайт загрузит страницу списка с ним.
  У [Duet](claude-web-delivery.md#channels-threads-and-duet) отдельное ограничение: комнаты без ссылки в данных
  подключённого аккаунта автоматически не обнаруживаются.
- Раннер складывает их в `seen-chatgpt-<аккаунт>.json` в каталоге черновиков (`adapters/browser/seen_chats.rs`). Страница
  отдаёт только верх списка, поэтому отсутствие чата в нём не значит, что чат удалён: старые добираются по мере работы. Уже увиденные чаты и треды не исчезают при достижении 2 000 записей.
- `listSessions {inventory:true}` называет эти чаты, владелец регистрирует их сам (`self_registering` в `profiles.rs`).
- Первая страница списка чатов приходит не запросом, а внутри HTML (поток React Router, строки `P<n>:[…]`):
  скрипт разбирает её из тегов `<script>` после загрузки документа. Пока раннер занят записью, список отвечает
  тем, что уже известно, а новое забирает следом.
- Чат из списка виден, но никем сам не читается и не продолжается: сторож, колбэки и автопилот берут только чаты, куда
  herder писал или которые открыты во вкладке. Чтение или сообщение по просьбе открывает ему отдельную вкладку.

## Треды Dot (задачи из «Активности»)

- Задача Dot это сессия `dottask_<32 hex>`, её родитель (`parentThreadId`) это сессия Dot. Чистые решения:
  `adapters/chatgpt/dot_tasks.rs`; вкладка и расписание: `adapters/browser/sessions/tasks.rs`; страница: операции `dotTasks`
  и `dotTaskClose` в `native/dots_page.rs`.
- У задачи нет своего адреса: она открывается рядом с комнатой Dot, со своей перепиской и своим полем ввода. Чтение и
  отправка идут во вкладке её Dot; после них задача закрывается, иначе следующее сообщение в комнату ушло бы в задачу.
- Своих запросов нет: herder открывает панель Summary, смотрит ответы, которые страница загрузила сама
  (`/backend-api/tbo/<dot>/activity/topics`, `/backend-api/messaging/rooms/<room>/activity/topics/<topic>/messages`), и
  закрывает её. Список смотрится за ответом `listSessions {inventory:true}` раз в 30 минут: во вкладке
  этого Dot, а если её нет, в общей вкладке для чтения. Занятый записью раннер сразу отвечает сохранённым списком,
  но тоже обновляет чаты и треды в фоне. У каждого подключённого аккаунта свой обход: следующий не начинает
  открывать вкладки, пока предыдущий не закончен, даже если тот вышел за интервал повтора.
- Статус сайта (`in_progress`, `needs_attention`, `complete`) лежит в `meta.taskStatus`; `status` сессии остаётся `unknown`.
  Если задачу нельзя открыть, чтение отвечает одной карточкой из списка (название, статус, описание).

## Архив

`session_archive` убирает чат из списка и на самом chatgpt.com (`PATCH backend-api/conversation/<id>`, `is_archived`), а не только в herder. Раннер запоминает просьбу файлом рядом с черновиками и выполняет по одной раз в 15 секунд в уже открытой вкладке; после 429 ждёт от 10 минут, с удвоением. Перед новым сообщением в архивный чат раннер сначала возвращает его. Чаты, которые открыл не herder, на сайте не меняются. Код: [site_archive.rs](../crates/herder/src/adapters/browser/sessions/site_archive.rs), проверка: `tests/native/chatgpt_archive_smoke.py`.

Чаты расписаний herder убирает сам через несколько минут после ответа. Статус в списке для этого не нужен: чат без вкладки числится «unknown», а уже ответивший может годами числиться «running», поэтому для таких строк решает запись самого запуска ([archive_sweep.rs](../crates/herder/src/workflows/archive_sweep.rs)). Чат на один ответ, который запуск сам остановил после неудачи, тоже уходит в архив: остановка держит остальные чаты, но не этот.
