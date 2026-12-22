# Нагрузка herder в простое

Замер server-100, 23.12.2026, релиз `747bafff`, без работы: 1,4–2 ядра, 250 ГБ чтений из кэша и 4 ГБ записи за 18 минут при `state.db` 94 МБ. Профиль `perf` (доля от времени процесса) и причины:

| Доля | Что | Причина |
| --- | --- | --- |
| 40 % | сторож сессий, каждые 2 с на каждого владельца | полный проход по `intents` (22 835 строк): нет индекса по `target` и `created_at` |
| 20 % | тик workflow, каждую секунду | разбор `state.workflow-jobs.json` (28 МБ, 5 832 задания, живое одно); этот же файл целиком переписывало каждое изменение |
| 14 % | скан аренд, каждую секунду | открытие и блокировка файлов 8 308 пустых ресурсов в `~/.herder/leases` (8 301 оставили тесты) |
| 8 % | открытие базы | сверка схемы объект за объектом при каждом открытии |

## Как устроено теперь

- `state.workflow-jobs.json` хранит живые задания и завершённые за последний час. Старые завершённые переезжают пачками в `state.workflow-jobs.history.jsonl` (только дозапись, строка на задание). Ничего не удаляется: `job_get`, `job_list` и защита от повтора по `request_key` читают оба файла. Периодический код обязан брать `JobRegistry::live()`, а не `list()`.
- Скан аренд открывает только ресурсы с держателем или очередью.
- Поиск неизвестных отправок идёт от новых строк к старым и останавливается на границе окна.
- Сверенная схема запоминается по файлу и `PRAGMA schema_version`.

## Откат

Релиз до этой правки не читает `history.jsonl`: старые завершённые задания не видны, и защита от повтора для них не действует. При остановленном сервисе верните их в общий файл:

```sh
python3 - state.workflow-jobs.json state.workflow-jobs.history.jsonl <<'PY'
import json, os, sys
store, history = sys.argv[1:]
jobs = {}
for line in open(history):
    try: job = json.loads(line)
    except ValueError: continue
    jobs[job["id"]] = job
for job in json.load(open(store))["jobs"]:
    jobs.pop(job["id"], None); jobs[job["id"]] = job
os.umask(0o077)
with open(store + ".merged", "w") as out:
    json.dump({"jobs": list(jobs.values())}, out, ensure_ascii=False, separators=(",", ":"))
    out.flush(); os.fsync(out.fileno())
os.replace(store + ".merged", store)
os.rename(history, history + ".merged")
PY
```

## Как повторить замер

`/proc/<pid>/io` и `ps -o time` с интервалом в минуту; затем `perf record -g --call-graph dwarf -p <pid> -- sleep 12`.
