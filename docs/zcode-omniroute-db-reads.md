# ZCode tasks-index и OmniRoute storage читаются только после изменения

## Кто читал базы

30.12 herder-http читал две локальные базы повторно на каждый запрос, хотя файлы
не менялись:

| Путь | Кто вызывал | Что читалось |
| --- | --- | --- |
| `~/.zcode/v2/tasks-index.sqlite` | `herder_zcode_ahap` → `Observer::session_rows` на каждый `listSessions`, `getSession`, `listActiveSessions`, `getRawTranscript`, `getQueuedContinuationState`, `getSessionMessages`, `subscribeEvents`; его зовут список панели, чтение владельца и callback-опрос | полный проход по `tasks` (около 3 МБ) и запросы к `~/.zcode/cli/db/db.sqlite` по каждой задаче |
| `~/.zcode/v2/tasks-index.sqlite` | `herder_native_stdio --harness zcode` → `owner_zcode::Store::inventory/find/probe` | полный список задач и поиск по id |
| `~/.omniroute/storage.sqlite` | `plan_accounts::read` (снимки квот через `read_plans`, `watch_status`, `worker_limits`), `plan_credentials::omniroute_entries`, `router_quota::router_backends`, `worker_usage::connections`, `omniroute_credits::load`, `/api/quota-lens` в herder-http | один запрос последних `quota_snapshots` читал около 15 МБ страниц на каждый вызов |

`archive::locate` и `permission_rpc` читают tasks-index только при подписке на
события или операции записи, не в опросе.

## Новый порядок чтения

Общий `herder::application::read_cache::Memo` держит последнее чтение по ключу и
отпечаткам файлов (сам sqlite-файл и его `-wal`). Повторный вызов возвращает
сохранённое значение без открытия базы. Полное чтение снова происходит, когда:

- изменился файл базы или его WAL;
- пришло событие: события ZCode (`events_edge`) сбрасывают факты своей сессии,
  а остальные события — ещё и список задач;
- прошёл редкий период сверки из настроек времени выполнения.

Для `plan_accounts::read` перед полным чтением проверяются `max(id)` снимков
и активные подключения провайдера: id, статус, приоритет, email и имя.
Запись в `call_logs` меняет WAL, но если проба не изменилась и срок сверки
не наступил, полный запрос не повторяется. Проба и полный запрос читают
один снимок SQLite. Сверка также обнаруживает правки уже существующих
снимков квоты, не меняющие `max(id)`. Для ZCode факты `db.sqlite`
кэшируются по сессии; отпечатки файла и WAL и события покрывают изменения,
а редкая сверка — пропущенные.

## Период сверки

В существующем `harness-runtime-settings.json`:

```json
{
  "zcodeTasks": { "reconcileSeconds": 1800 },
  "omnirouteStore": { "reconcileSeconds": 1800 }
}
```

По умолчанию 1800 секунд (30 минут), допустимо 60–86400. Отсутствующее,
нулевое или некорректное значение даёт значение по умолчанию; настройка
перечитывается без рестарта. Первое чтение не считается сверкой. На каждой
сверке пишется строка `… reconcile: missed_changes=… missed_total=… event_changes=… had_signal=… changed=…`.
Сверка с неизменной пробой и обновившимся WAL отмечает найденное отличие как
`missed_changes=1`; непрерывные записи в журнал не скрывают результат. Если
проба зафиксировала изменение или не удалось отделить запись WAL от значимого
изменения, `had_signal=true` и отличие не прибавляется к `missed_total`.
По журналу можно подобрать значение по умолчанию.

У диагностического `quota-lens` окно запросов движется с часами. Он хранит
до 32 нормализованных наборов параметров и обновляет результат при смене
файла/WAL или переходе в следующий интервал `reconcileSeconds`, чтобы строки
со временем выпадали из окна и без новых записей.
