# Паритет Qoder: TypeScript → Rust

Сверка удалённого `src/adapters/qoder.ts` (TS, удалён в ветке `claude/remove-ts-hermes-qoder`) с портом `crates/herder/src/adapters/qoder_port/`
(`mod.rs`, `runtime.rs`, `rows.rs`, `process.rs`, `tests.rs`), `qoder/mod.rs` (`QoderReader`) и
бинарём `crates/herder/src/bin/herder_qoder_ahap.rs`.

Статусы: **портировано** (есть в Rust и покрыто тестом), **расхождение** (поведение отличается
осознанно, причина указана), **открыто** (в Rust нет, в этом PR не переносится).

## Методы адаптера

| TS метод / поведение | Rust | Статус |
|---|---|---|
| `init()`: `qodercli --version`, таймаут 10 с, ошибка при сбое | `plan` `init` → `Run(["--version"], 10)` | портировано; при занятости или 4 слотах возвращается сбой (`Unavailable`), TS такой проверки не делает. Расхождение: слотовый лимит |
| `listSessions()`: проход `projects/*/*.jsonl`, статус running по `pgrep` | `State::sessions`, `external_running()`, `process::running_from_pgrep` | портировано. Расхождения: сортировка по строке, а не по `Date` (для ISO совпадает); одинаковый id в двух проектах убирается (TS отдаёт оба); id с точкой отвергается `valid_id` (защита аргументов `--resume`) |
| `getSession(id)` | `plan` `getSession` | портировано |
| `sendMessage(id, {message, queue})`: `-p … --resume id --output-format json [--model]` | `resume_args`, `plan` `sendMessage` | портировано. Синхронный вывод ограничен 1 МиБ (как `maxBuffer` у `execFile`); раньше порт резал вывод на 64 КБ и падал на длинном ответе. Расхождения: слот/лимит «CLI busy», неизвестные ключи опций дают явную ошибку, а не игнорируются |
| `sendMessage` с `queue`: detached-запуск, ответ `ok` | `Run(…, queued=true)` | портировано; ответ `ok` после успешного spawn (TS отвечает до spawn) |
| `stopSession(id)`: SIGTERM процессу `qodercli` (любому, найденному `pgrep`) | `plan` `stopSession`, `runtime` `terminate` | портировано. Расхождение: порт отменяет свой job и ждёт завершения, TS возвращает `ok` сразу после SIGTERM |
| `respondPermission` → `{ok:false, error}` | `plan` → `control(PERMISSION_PROMPTS)` | портировано (раньше метод отсутствовал в профиле AHAP) |
| `setPermissions` → `{ok:false, error}` | `plan` → `control(PERMISSIONS_AT_STARTUP)` | портировано (раньше отсутствовал) |
| `changeModel(sessionId, model)`: пустой id меняет модель по умолчанию | `plan` `changeModel` → `Set` / `SetDefault` | портировано. Раньше пустой id давал «not found», а отсутствие модели вызывало `unwrap` и падение процесса |
| `listModels()`: `--list-models`, парсер `parseQoderListModels` | `plan` `listModels`, `models()` | портировано (правила фильтра совпадают). Таймаут 2400 мс, как в TS |
| `resumeSession(id)` | `plan` `resumeSession` | портировано |
| `getTranscript(id)` → текст `User:`/`Assistant:`, срез 2000 символов | `plan` `getTranscript` → `claude::native::transcript` | портировано (тот же формат). Расхождение: в Rust попадают только строки user/assistant, TS берёт любую строку с текстом как Assistant |
| `getRawTranscript(id)` → байты JSONL, `native-file` | `runtime` ветка `getRawTranscript` → `native::raw` | портировано; профиль AHAP теперь объявляет метод для Qoder (раньше ветка была недостижима) |

## Разбор JSONL (`parseSessionFile`, `extractContent`, `extractTranscript`)

| TS правило | Rust | Статус |
|---|---|---|
| Роль: `message.role` если строка, иначе `entry.type`; `type: user` всегда user | `rows::role` | портировано, таблица в `rows::tests` |
| `extractContent`: строка как есть; массив `text`-частей через пробел с `trim` | `rows::text` | портировано (раньше без `trim`) |
| Сообщение попадает в список, если текст непустой | `rows::message` | портировано |
| `messageCount` считает строки user/assistant даже с пустым текстом | `project_session` через `rows::role` | портировано (раньше считались только непустые) |
| Сессия без сообщений и битый файл всё равно попадают в список | `project_session` возвращает значение всегда | портировано (раньше такие сессии пропадали) |
| `title` = первое user-сообщение, 120 символов; `lastMessage` = последнее assistant (иначе user), 300 символов | `project_session` | портировано. Расхождение: срез по символам, а не по UTF-16 единицам |
| `lastActivity` из `timestamp` или mtime; `model` из `entry.model` / `message.model`; `cwd` из строк | `project_session` | портировано |

## Вне TS-адаптера

| Элемент | Где | Статус |
|---|---|---|
| `QoderReader` (`qoder/mod.rs`) для scoped MCP `read_messages` | `qoder/mod.rs` | не трогался: тот же `message()` используется Claude-маршрутом (`claude/native.rs`), поэтому правила Qoder вынесены в `rows.rs` |
| `getSessionMessages`, фильтр `cwd` в `listSessions`, `getParent`/`listChildren` | `plan` | только в Rust (расширение AHAP, в TS нет) |
| Бинарь `herder_qoder_ahap` | `bin/herder_qoder_ahap.rs` | без изменений, вызывает `serve()` |

## Настройка запуска (#1457)

В `ea0891892^:src/index.ts` рабочий путь через `AcpAdapter` читал `QODER_ARGS` для запуска и каталога. В реестре AHAP задайте `env.QODER_ARGS` строкой с JSON-массивом строк. Пустая строка или отсутствие переменной оставляют команду без префикса. Каждый элемент передаётся отдельным аргументом перед параметрами CLI без оболочки. Поле `args` реестра относится к самому процессу AHAP.

`crates/herder/tests/qoder_ahap.rs::configured_qoder_prefix` проверяет на подставном CLI аргументы и маркер окружения: версия и каталог используют `QODER_CWD`, продолжение — каталог сессии. Без `QODER_CWD` используется рабочий каталог процесса AHAP. [До исправления](https://github.com/megamen32/agent-herder/actions/runs/52077359694/job/161025746113) маркер дошёл, а CLI получил только `--version`.

## Открыто (не в этом PR)

- Слотовый лимит у `init` оставлен как есть.
- Удаление `src/adapters/qoder.ts` выполнено вместе с `src/model-catalog/qoder.ts` (единственный импортёр), парсером `parseQoderListModels` и его тестами. Живых вызовов TS-класса не было. Правило `ts-removal-with-port` выполнено.
- Непокрытое Rust-тестами правило фильтра `--list-models` (строки `Model`, `----`, `error reading model list`) было проверено только TS-тестом, который удалён. Нужен Rust-тест на `qoder_port::models`, см. `ROADMAP.md`.
- Общий runner `runtime::run` (Codex) ограничивает stdout 1 МиБ; отдельный Claude-маршрут сохраняет лимит 64 КБ.
