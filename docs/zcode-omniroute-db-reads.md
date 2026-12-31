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

Для `plan_accounts::read` перед полным чтением делается дешёвая проверка
(`max(id)` снимков и строки подключений провайдера): запись в `call_logs`
меняет файл, но не обновляет квоту, и полный запрос не повторяется. Для ZCode
факты `db.sqlite` кэшируются по сессии; отпечаток главного файла и события
покрывают изменения, а редкая сверка — пропущенные.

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
сверке пишется строка `… reconcile: missed_changes=… missed_total=… event_changes=…`,
по ней после выкладки видно, как часто сверка находит то, чего не сообщили
события, и можно подобрать значение по умолчанию.
