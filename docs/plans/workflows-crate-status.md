# Вынос workflows в крейт: статус

Обновлено 18.12. Цель: движок workflows как библиотека (`workflows-core`), которую можно использовать вне herder (например, GPT Admin). Без изменения поведения `herder::workflows`.

## Сделано
- A01–A16 (#407–#432): журнал, resume, квитанции, компилятор, граф, блоки, состояние, schedule/cron, QuickJS-гость, HTTP-запросы.
- Разбиение корня `workflows.rs` до ~110 строк и вынос тестов (#645–#685).
- C02–C05: provider_error, model/digest/retry/timers, exec_receipt, journal (JournalValue, settlement, replay-ответы).
- C01: пустой крейт `crates/workflows-core` (отдельный `[workspace]`, как `herder-http`), подключён зависимостью к `herder`.

## Осталось
- B01–B05: чистый редьюсер `step` (один эффект за шаг) и барьеры квитанций.
- C02–C06: модель эффектов и решений. C07–C08: порты хоста и редьюсер. C09–C10: гость и VM (QuickJS как опциональный адаптер). C11: проверка автономного потребителя.
- Порядок переноса: сначала модули без зависимостей от `adapters`, `mcp`, `auth` (`journal`, `resume`, `retry`, `timers`, `provider_error`, `schedule`, `graph`, `state`, `definition`/`definition::file_format`), затем те, что трогают порты.

## Порядок C04–C08 (зависимости)
Журнал зависит от `ExecJournal`/`ExecError`/`PreparedExec` (из `native_receipt`) и `JournalSettlement`, поэтому:
1. C04: `native_receipt` → `workflows_core::exec_receipt` (чистый, serde+sha2). Сделано.
2. C05: `JournalValue`, `JournalSettlement`, `Journal`, чистые части `journal.rs` (`sequence_journal`, `stamp_journal`, `journal_revision`, `should_read_receipt`); `native_exec::ReplayLoader` остаётся в хосте, в ядро идёт через параметр-функцию. Сделано.
3. C06: `resume` (чистая логика поверх `Journal`), `state`, `schedule` (чистые вычисления), `graph`, `definition`. (resume — сделано; state, schedule, graph, definition — дальше). + store_model (определения, триггеры, WorkflowFile, state-записи), graph, schedule (чистые решения; cron — порт `next_fire`), state_write (планирование записи state).
4. C07: порты хоста (трейты ask/exec/wait/state) и модель эффектов.
5. C08: редьюсер: `reducer::ReplayState` (решение по каждому эффекту: ответ из журнала или pending с issued_rev) и `reducer::finish` (итог шага). Сделано; QuickJS-адаптер в herder теперь только вызывает их. Дальше: барьеры квитанций B01–B05 (порядок settlement при resume) и C09–C11 (гость/VM как опциональный адаптер, автономный потребитель).
Каждый шаг: re-export в `herder::workflows`, тесты переезжают, JSON не меняется.

## Правила
Один модуль за PR, `herder::workflows` реэкспортирует перенесённое, старый JSON и ключи неизменны, чистые функции с табличными тестами, файлы ≤600 строк.

## C11: автономный потребитель
`crates/workflows-core/tests/standalone_consumer.rs` ведёт workflow только на API крейта (без herder и QuickJS): replay → pending → ответ хоста → replay до завершения, плюс сериализация журнала и resume. Это контракт для внешних потребителей (GPT Admin). Остаются: барьеры квитанций B01–B05 как отдельные тесты порядка settlement, QuickJS-гость как опциональный адаптер (C09–C10), деплой main.

## B01: редьюсер без I/O
`ReplayState::call` возвращает `Call::Answer` или `Call::ReadReceipt`; хост сам читает квитанцию (порт `ReplayLoader` живёт в herder) и передаёт результат в `answer_receipt`. Крейт больше не вызывает загрузчик (замечание Codex к #846).
