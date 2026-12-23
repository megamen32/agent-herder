# Паритет Hermes: TypeScript → Rust

Сверка удалённого `src/adapters/hermes/adapter.ts` (TS, удалён в ветке `claude/remove-ts-hermes-qoder`) с портом AHAP
`crates/herder/src/adapters/hermes_port/` (`mod.rs`, `job.rs`, `rows.rs`, `methods.rs`,
`observe.rs`, `tests.rs`, `watchdog.rs`) и бинарём `crates/herder/src/bin/herder_hermes_ahap.rs`
(вызывает `hermes_port::serve()`).

`crates/herder/src/adapters/hermes/mod.rs` в этот порт не входит: это нативный scoped-reader
(`HermesReader`) для `herder_native_stdio`, он подключается через `#[path]` и AHAP его не использует.

Статусы: **портировано** (есть в Rust и покрыто тестом), **расхождение** (поведение отличается,
причина указана), **открыто** (в Rust нет, в этом PR не переносится).

Причина «Method not found»: до этого PR профиль AHAP объявлял 4–8 методов. Все остальные TS-методы
(`listSessions`, `getTranscript`, `changeModel`, `respondPermission`, …) возвращали `-32601`.
Теперь каждый TS-метод из таблицы ниже либо объявлен и отвечает, либо явно помечен как «открыто».

## Методы адаптера

| TS метод / поведение | Rust | Статус |
|---|---|---|
| `init()`: probe `conversations_list` | `serve` → `"init"` → `Null` | расхождение: нет probe и ошибки при сбое |
| `isReady()` | `readiness::ready`, `Gateway::call` и `Job::call` | портировано. Расхождение: gateway готов сразу после валидации endpoint и токена, без пробы соединения; job готов, пока владеет строкой job |
| `getExecutionProfile()`: `HERMES_HEALTH_*` с умолчаниями | `methods::execution_profile`, `stateless` | портировано. Launch CLI-job теперь берёт тот же профиль (раньше был захардкожен `openai-codex/high/terminal`) |
| `listModels()` / `readModelCatalog()`: `HERMES_HEALTH_MODEL` | `methods::models`, `stateless` | портировано. `readModelCatalog` не AHAP-метод, отдельно не переносится |
| `listSessions(options)`: локальные jobs + observed `conversations_list` | gateway: `observe::read_tool` + `rows::observed_sessions`; job: `methods::local_sessions` | портировано для gateway. Расхождение: job-режим не вызывает observation и не добавляет observed rows; `cwd` наблюдаемых строк = текущий каталог процесса |
| `findNamedSessions(name, cwd)` | gateway: op `find` в `Gateway::find`; job: `methods::named_local` | портировано |
| `getSession(id)` | gateway: `session` op (`mod.rs`), при пустом результате или сбое observation `conversation_get` → `observe::observed_session`; job: строка | частично. Открыто: job-режим не делает observation fallback для чужого id |
| `getSessionMessages(id, limit)` | gateway: `messages_read` → `rows::observed_message`; job: `Action::Messages` | портировано. Расхождение: в job-режиме чужой id даёт ошибку, TS идёт в observation |
| `getTranscript(id)` | gateway: observed messages → `rows::transcript`; job: `transcript` (последние 200) | портировано. Расхождение: job-режим с чужим id возвращает `null`, TS идёт в observation |
| `getRawTranscript(id)` | gateway: `observed(messages_read, limit 200)` → `rows::observed_message` → `raw_transcript::export`; job: `methods::stateless` → `null` | портировано для gateway. Расхождение: job-режим отдаёт `null` (TS отдаёт trace с stdout/stderr, Rust их не хранит); при превышении кадра 4 MiB отдаётся `null`, а не усечённый архив |
| `sendMessage(id, options)` | `Gateway::call` / `Job` `Launch` | портировано. Launch теперь записывает user-сообщение в transcript, как TS `sendJob` |
| `sendActiveMessage(id, options)` | gateway: `steer::options` и `steer::plan` (чистые), `Gateway::steer` (op `steer`, claim входа, один post) | портировано для gateway. Расхождения: store HumanStop (`isHeld`) в Rust не читается, учитывается только `human_stop.held` строки сессии; гейт TS-вызывающего (`coordination-active-delivery.ts`) остаётся главным; вход claim-ится до post, повтор отвечает квитанцией, а не вторым steer; job-режим метод не объявляет (TS отвечает отказом-объектом) |
| `getMessageAdmission(id, inputId)` | `Request::Receipt` | портировано (без изменений) |
| `getCoordinationMessageAdmission(id, inputId)` | `Request::Receipt` (тот же маршрут) | расхождение: поле `pending` не возвращается; id без префикса `agent:` даёт `unknown`, TS разрешает alias через `getSession` |
| `createSession(options)` | `Request::Bind` / job `Create` | портировано для job: модель из `HERMES_HEALTH_MODEL` или `gpt-5.6-luna` (`profile::create_model`), `options.model` не используется, как в TS. Gateway: bind без изменений |
| `changeModel(id, model)` | gateway: `methods::gateway_model` (точное совпадение с выбранной моделью); job: `methods::job_model` | портировано |
| `stopSession(id)` / `cancelTurn(id)` | job: `plan` `Cancel`; gateway: `stateless` с явной ошибкой | портировано. Расхождение: job вне `running` возвращает ошибку, TS возвращает `ok` |
| `terminate(id)` | job: `Cancel` (как stop); gateway: `stateless` с явной ошибкой | портировано, та же оговорка по статусу, что у stop |
| `detach(id)` | job: `methods::detach` + остановка running-job; gateway: `ok` | портировано |
| `respondPermission` / `setPermissions` | `stateless`, тексты ошибок из TS | портировано (явный отказ, как в TS) |
| `recover` / `forkSession` / `resumeSession` | `stateless`, тексты ошибок из TS | портировано (явный отказ) |
| `subscribeEvents` / `pollEvents` | job: `events.rs` (чистые решения), `job.rs` (эффекты монитора), `sink.rs`; один `serve_stream` с общей очередью stdin | портировано для job: `session.created`, `turn.started`, `turn.completed`/`turn.failed` (один раз на монитор), `message.updated` на каждую строку прогресса, `model.changed`. Расхождения: gateway событий не выдаёт (TS берёт их из MCP-уведомлений); `process.connected`/`disconnected` и уведомления MCP не портированы (нет постоянного observation-клиента); `turn.started` после успешного spawn, а не до него |
| `Gateway` ops `bind`, `send`, `receipt`, `session` | `Gateway::call` | портировано (без изменений) |

## Проекция сессий (`rows.rs`, чистые функции)

| TS правило | Rust | Статус |
|---|---|---|
| `iso`: число — секунды, непустая строка как есть, иначе эпоха | `rows::iso` | портировано, таблица в `rows::tests` |
| `toSession`: `title` = `display_name` \|\| `chat_name` \|\| id; `lastActivity` из `updated_at` | `rows::session_row` | портировано |
| `toSession`: `model` и `costUsd` только если заданы; `messageCount` не задаётся | `rows::session_row` | портировано |
| `toSession`: `meta` (`createdAt`, `sessionId`, `origin`, токены, стоимость, `lineage`, `history`) | `rows::session_row` | портировано. Расхождение: `createdAt` принимает только RFC 3339 (`Date.parse` в TS мягче) |
| `listSessions` отбрасывает строки без `session_key` | `rows::observed_sessions` | портировано |
| маппинг `messages_read`: id из числа или строки, иначе `session:index`; роль по умолчанию `system`; `timestamp` только если задан | `rows::observed_message` | портировано |
| `getTranscript`: `role: text` построчно | `rows::transcript` | портировано |

## Чистые решения (`methods.rs`) и эффекты

- `methods::stateless` отвечает без состояния и без I/O; `mod.rs` вызывает его до маршрутов Gateway и job.
- `observe.rs`: кадры JSON-RPC (`initialize`, `notifications/initialized`, `tools/call`), разбор ответа
  и `payload` (TS `unwrap` + `resultJson`) — чистые функции. Единственный эффект — `read_tool`:
  запуск `hermes mcp serve` на один обмен, таймаут 2,5 с, `kill_on_drop`, без `AGENT_RESUME_HERMES_TOKEN`
- `profile.rs`: advertised-методы по маршруту и модель job `createSession`. `events.rs`: классификация событий CLI-job. `steer.rs`: опции и тело `steer` с проверкой живого хода. `sink.rs`: единственный эффект отправки события в очередь. Все четыре — чистые или тонкие, таблицы в `#[cfg(test)]`.
  в окружении дочернего процесса. Любой сбой даёт `None`, и ответ уходит по ветке TS `catch`.

## Открыто (не в этом PR)

- Уведомления MCP (`attachNotificationBridge`), `process.connected`/`disconnected`, события gateway-режима.
- `getRawTranscript` в job-режиме: нужен буфер stdout/stderr CLI-job (TS `trace`) и редакция как TS `redactSensitive`. Сырой буфер без неё утёк бы секреты, поэтому не переносим без редакции.
- `init` без probe `conversations_list`: проба зависит от необязательного observation-моста, а fail open не даёт отказать из-за него. Открыто.
- Job-режим: observation для `getSession` / `listSessions` / `getSessionMessages` / `getTranscript` с чужим id.
- Store HumanStop: Rust-адаптер не читает `human-stop-store` напрямую (см. `sendActiveMessage`).
- `pending` в ответе `getCoordinationMessageAdmission`.
- Удаление `src/adapters/hermes/adapter.ts` выполнено: по решению владельца на TS остаются только веб-UI и bezbrowser.
  Живых вызовов TS-класса в `src/` не было (конструктор нигде не вызывался). Открытые пункты выше переехали в `ROADMAP.md`.
  Канарейка `scripts/native-hermes-herder.mjs` переведена на AHAP (`herder_hermes_ahap`); живой прогон на сервере-44 не выполнен, см. `ROADMAP.md`.
- Живая сверка `examples/adapter_matrix` для Hermes не запускалась: матрица требует сборки TS (`npm ci`, `build:core`).

## Проверка

- Добавлено в этом PR: `raw_transcript.rs` (`coverage`, `archive_bytes`, `export`), `readiness.rs` (`ready`),
  `methods::tests::raw_transcript_is_gateway_only`. Тесты написаны в том же шаге, что и код; красный прогон до реализации не снимался.
- `cargo test --locked --lib adapters::hermes`: 38 passed. `adapters::ahap`: 100 passed.
- `cargo check --locked --bins` проходит. Предупреждения в затронутом коде отсутствуют.
- TDD: таблицы `rows::tests` и `methods::tests` сначала запускались на заглушках `todo!()` и падали,
  затем реализованы.
- Наблюдение через `hermes mcp serve` проверено вручную на скрипте-заглушке (`initialize`, `tools/call`
  для `conversations_list` и `messages_read`); в PR этот прогон не оставлен.

## Проверка remainder-PR (events, steer)

- Красный прогон: 9 новых таблиц (`events`, `steer`, `profile`, `methods`, `observe`) сначала падали на `todo!()`-заглушках.
- `cargo test --locked --lib adapters::hermes`: 47 passed. `cargo check --locked --bins` и `cargo build --bin herder_hermes_ahap`: без ошибок.
- Stdio-проверка бинаря, без живого Hermes: job-режим — `session.created` доходит через `pollEvents` после `subscribeEvents`; gateway-режим с закрытым портом шлюза — `sendActiveMessage` отвечает `skipped_inactive`, `getSession` отдаёт `null`, `subscribeEvents` подтверждается.
- Живая приёмка против настоящего `hermes mcp serve` и шлюза не проводилась.
