# Launcher 19 — изолированный прогон, 13 декабря 2026

**Изолированная приёмка: пункты 1–15 и откат на TS.** База `a823feef`, server-100.
**16–18 сняты по аудиту** [#345](rust-port-dedup-audit.md): заменены workflows, waits и automations.
Проверен собранный `herder launcher`, отдельный одноразовый процесс на каждый
проход. Порты принадлежат тестовому провайдеру на loopback, не HTTP-панели.
Рабочий профиль, сервис и systemd не использовались. Реальных вызовов не было.

## Воспроизведение и откат

1. Остановить TS на стенде, дождаться всех ответов. Подготовить приватный DIR
   с маркером `.isolated-launcher` и копией `unfinished.json` версии 1. В прогоне
   использованы две копии `/home/roomhacker/work/accept-launcher19/seed`:
   `reference` для TS и `final` для Rust → TS. Это синтетические записи Codex в `/isolated`, не боевые данные.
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
4. Для повторения теста задать `LAUNCHER_BIN` (абсолютный путь
   к собранному herder), `LAUNCHER_FIXTURE` (исходный seed, тест создаёт приватную копию), выполнить из crates/herder
   `cargo test --locked --bin herder isolated_restart -- --ignored --nocapture`.
   Для второго прохода задать `DROP_RECEIPT=1`.

## Лог процессов (сокращён)

```text
TS reference recoverPending: resume:recover, send:recover; stop: no calls
TS reference: recover 0 active accepted_pending; stop 0 active terminal_observed true
final 127.0.0.1:39703
Rust launcher disabled
shadow: recover=send stop=stop
provider: {"cause":"process.disconnected","cwd":"/isolated","harness":"codex","model":null,"sessionId":"recover"}
concurrent run: lock acquisition failed because the operation would block
run: recover=send receipt=accepted stop=stop
restart: recover=accepted stop=stop
rollback: recover=accepted stop=stop
provider connections: 1
TS recoverPending after rollback: []
TS list: recover 0 active accepted_pending; stop 0 active terminal_observed nonRetryableAdmission=true

lost receipt 127.0.0.1:24039
shadow: recover=send stop=stop
provider: recover process.disconnected
concurrent run: lock acquisition failed because the operation would block
UNKNOWN: missing receipt
restart: UNKNOWN: freeze both owners until reconciled
rollback: UNKNOWN: freeze both owners until reconciled
provider connections: 1
```

Оба процессных теста прошли. При первой сверке после подтверждения Rust оставлял
`recovering` и одну попытку. Тест воспроизвёл расхождение; после исправления
обе стороны дают `active`, ноль попыток и `accepted_pending`. На откате запущен
настоящий `UnfinishedSessionLauncher.recoverPending()` сразу после возврата файла,
без промежуточного изменения записи. Фальшивый адаптер вернул interrupted для
turn/input, как и для контрольного запуска TS. Повторных вызовов не было.

## Покрытие плана

`cargo test --locked --lib launcher` из crates/herder, число тестов по модулям:

| Пункты | Модули в порядке плана | Тесты |
|---|---|---|
| 01–05 | identity, settings, registry, admission, models | 6, 3, 6, 7, 6 |
| 06–10 | read, context, turn, quota, judge | 8, 12, 6, 5, 8 |
| 11–15 | plan, observation, facade, mutation, cold | 7, 9, 7, 10, 5 |

Дополнительно два теста переключателя. TS: все именованные наборы из строк
01–15 исходного плана плюс `unfinished-session-launcher`, `session-supervisor`,
`autostart-source-integration`: **493/493, 46 файлов**. Сначала конвертация дала
502 из-за отсутствия нативного SQLite после `npm ci --ignore-scripts`; после
`npm rebuild better-sqlite3` прошли и отдельная проверка, и весь набор.

## Что не доказано

Сквозное сравнение ограничено решением об отправке, STOP, счётчиком и фазой
на двух записях. Остальные сценарии покрыты отдельными наборами, не попарной
трассировкой всех эффектов. Проверена потеря ответа, не SIGKILL.
Блокировка проверена между процессами Rust; обязательна остановка прежнего
владельца. Команда не заменяет штатные проверки допуска к реальным отправкам.
