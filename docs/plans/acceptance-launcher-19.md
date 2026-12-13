# Launcher 19 — изолированный прогон, 13 декабря 2026

**Частичная приёмка. Не переключать рабочий сервис.** База `a823feef`, server-100.
Проверен собранный `herder launcher`, отдельный одноразовый процесс на каждый
проход. Порты принадлежат тестовому провайдеру на loopback, не HTTP-панели.
Рабочий профиль, сервис и systemd не использовались. Реальных вызовов не было.

## Воспроизведение и откат

1. Остановить TS на стенде, дождаться всех ответов. Подготовить приватный DIR
   с маркером `.isolated-launcher` и копией `unfinished.json` версии 1. В прогоне
   использованы две копии `/home/roomhacker/work/accept-launcher19/seed`:
   `state` и `unknown`. Это синтетические записи Codex в `/isolated`, не боевые данные.
   `recover`: active, attempts 0, process.disconnected, recoveryTurnId turn,
   recoveryInputId input. Для второй записи `stop` с acceptedAt вызван настоящий
   `UnfinishedSessionStore.markAdmissionStoppedByHuman` до старта Rust.
2. `AGENT_HERDER_LAUNCHER_OWNER=rust herder launcher shadow DIR` читает снимок.
   `AGENT_HERDER_LAUNCHER_OWNER=rust herder launcher run DIR PORT` отправляет JSON
   строкой только локальному тестовому получателю, ожидает `accepted` с переводом строки.
   Без переменной запуск отклоняется. Это стендовый протокол, не адаптер AHAP.
3. Дождаться выхода Rust, убрать переменную, вызвать `herder launcher rollback DIR`.
   Это проверка допуска: передача идёт через текущий файл, без восстановления
   старой копии. При UNKNOWN не запускать TS: сверить результат у провайдера.
   После аварийного завершения может остаться каталог блокировки или временный
   файл; автоматического снятия блокировки нет. TS не проверяет переменную.
4. Для повторения теста на свежей копии задать `LAUNCHER_BIN` (абсолютный путь
   к собранному herder), `LAUNCHER_FIXTURE` (DIR), выполнить из crates/herder
   `cargo test --locked --bin herder isolated_restart -- --ignored --nocapture`.
   Для второго прохода взять другую свежую копию и задать `DROP_RECEIPT=1`.

## Лог процессов (сокращён)

```text
state 127.0.0.1:34379
Rust launcher disabled
shadow: recover=send stop=stop
provider: {"cause":"process.disconnected","cwd":"/isolated","harness":"codex","model":null,"sessionId":"recover"}
concurrent run: lock acquisition failed because the operation would block
run: recover=send receipt=accepted stop=stop
restart: recover=accepted stop=stop
rollback: recover=accepted stop=stop
provider connections: 1
TS list: recover 1 accepted_pending; stop 0 terminal_observed nonRetryableAdmission=true
TS markAdmissionInProgress + list: recover 1 in_progress; stop 0 terminal_observed nonRetryableAdmission=true

unknown 127.0.0.1:31799
shadow: recover=send stop=stop
provider: recover process.disconnected
concurrent run: lock acquisition failed because the operation would block
UNKNOWN: missing receipt
restart: UNKNOWN: freeze both owners until reconciled
rollback: UNKNOWN: freeze both owners until reconciled
provider connections: 1
```

Оба процессных теста прошли. `cargo check --locked --bins` прошёл, 106 тестов
библиотеки по фильтру launcher прошли. После сборки core и tsc прошли 29 TS-тестов
из autostart-source-integration, human-stop-integration и codex-resume-receipt.

## Что не доказано

В этой базе нет подключённого семантического прохода и часов из этапов 17–18.
Не проверены равенство решений TS и Rust на общем потоке, discovery/judge,
фоновый старт, STOP во время вызова, история через клиент и перезапуск полного
сервиса. Проверена потеря ответа, не SIGKILL. Подтверждена запись прогресса
старым TS-хранилищем, не запуск автоматического TS-планировщика без дубля.
Блокировка проверена между процессами Rust; обязательна остановка прежнего
владельца. Команда не заменяет штатные проверки допуска к реальным отправкам.
