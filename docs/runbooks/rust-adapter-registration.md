# Регистрация Rust-адаптеров (AHAP) по одному харнессу

Статус: черновик для приёмки. Всё, что не удалось проверить в коде, помечено «не проверено».

## 1. Текущее состояние (прочитать в первую очередь)

- Rust — бэкенд по умолчанию для `codex`, `claude`, `opencode`, `minimax-code`, `fast-agent`, `acp`, `zcode`, `hermes`, `qoder` (`Backend::default_for`, `crates/herder/src/adapters/external_registry/mod.rs`). `chatgpt` и `zai` остаются на TS.
- Без записи в `AGENT_HERDER_EXTERNAL_ADAPTERS` кандидата нет, и `Registry::resolve` отдаёт старый маршрут (fail open).
- В текущем коде `Registry::from_env` и `Registry::resolve` вызываются только из тестов. Продуктового вызова, который читает эту переменную, в этом checkout не найдено. Значит, запись в переменной сама по себе может не дать эффекта. Перед приёмкой проверить по коду или стенду, какой процесс читает переменную (**не проверено**).
- Строка лога о выбранном бэкенде (раздел 4) добавляется функцией `Registry::resolve_logged`. Её тоже нет в продуктовом пути, поэтому строка появится только после подключения этого вызова (**не проверено на проде**).

## 2. Формат `AGENT_HERDER_EXTERNAL_ADAPTERS`

Источник: `Registry::parse` в `crates/herder/src/adapters/external_registry/mod.rs`.

- Значение — JSON-массив объектов, от 1 до 12 элементов. Пустая или неустановленная переменная означает «нет записей».
- Один объект на харнесс; дубль `harness` отклоняется.
- Допустимые `harness`: `codex`, `acp`, `claude`, `opencode`, `hermes`, `zcode`, `qoder`, `fast-agent`, `chatgpt`, `zai`, `minimax-code`.
- Поля:
  - `harness` — строка из списка выше (обязательно).
  - `command` — абсолютный путь к бинарю (обязательно), без NUL.
  - `args` — массив строк, по умолчанию пусто.
  - `cwd` — абсолютный путь; если не задан, берётся рабочий каталог resolve.
  - `env` — объект строка→строка; ключ не пустой и без `=`.
  - `requestTimeoutMs` — целое больше 0; по умолчанию 30000.
- Ошибка разбора отклоняет всё значение. Неизвестные поля молча игнорируются. В `docs/external-adapter-protocol.md` упомянут `shutdownGraceMs`, но в коде `Entry` его нет (**не проверено**, какое поведение актуально).

Шаблон (все пути — заглушки):

```json
[
  {
    "harness": "<harness>",
    "command": "/ABS/PATH/TO/<ahap-binary>",
    "args": [],
    "env": { "<ENV_NAME>": "/ABS/PATH/TO/<value>" },
    "requestTimeoutMs": 30000
  }
]
```

## Scoped owner profiles

Защищённые профили владельца подключают перечисленные ниже процессы напрямую
через [AHAP](../external-adapter-protocol.md#connecting-a-harness-in-the-owner-profile),
а не через отдельный реестр чтения. Сохраните прежние `instance`, `database`,
`gate` и `generation`. Понадобится заменить прежний профиль чтения перед
переходом на новую версию; не указывайте путь к обычному CLI вместо AHAP-процесса.

| Прежний профиль | Что указать в профиле владельца |
| --- | --- |
| `hermes` | `executable` — защищённая обёртка, которая задаёт абсолютный существующий каталог `HERMES_AHAP_STATE` и `HERMES_AHAP_MODE` (`job` или `gateway`), затем делает `exec /absolute/herder_hermes_ahap`. В режиме `gateway` передайте токен через защищённое окружение; `ahap_args: []`. |
| `qoder` | `executable` — `herder_qoder_ahap`; `ahap_args: []`, `code_home` — родитель каталога `.qoder`. Если нужны нестандартные пути или настройки CLI, задайте их в обёртке. |
| `minimax-code` | `executable` — `herder_ahap_minimax`; `ahap_args: []`, `code_home` — родитель `.minimax`. На этой версии бинарь объявляет методы чтения; профиль не добавляет право отправлять. |
| `acp` | `executable` — `herder_acp_ahap`; `ahap_args: ["acp", "profile-name", "/absolute/agent", "..."]`. Первое значение должно совпасть с `kind`; затем идут имя профиля ACP, команда и её аргументы. |
| `external`, `external-ahap` | Используйте точный ID, возвращаемый адаптером на `initialize`, как `kind`. Используйте `ahap_args: []` для бинаря без аргументов или сохраните `ahap_script`. Удалите прежний `AHAP_HARNESS` из `ahap_env`. |
| `fast-agent-archive` | `executable` — `herder_fast_agent_archive`; `ahap_args: ["/absolute/old-fast-agent-home"]`. Только чтение. |

Если в старом профиле использовался псевдоним другого ID (например,
`minimax` вместо `minimax-code`), старые регистрации не переатрибутируются
автоматически: зарегистрируйте нужные нативные сессии заново для фактического
ID. Обёртка должна использовать `exec` и не писать ничего, кроме AHAP, в stdout.
Разрешения и остановка на странице включаются только при поддержке точного
ответа и защищённой отмены ввода соответственно.

## 3. Минимальная запись по харнессам

Бинари берутся из `crates/herder/src/bin/` (автообнаружение Cargo). Сборка: `cargo build --locked --release --manifest-path crates/herder/Cargo.toml --bin <name>`. Путь установки — `/ABS/PATH/TO/`.

| Харнесс | Rust AHAP-бинарь | Обязательное окружение (из кода) | Замечания |
|---|---|---|---|
| codex | `herder_codex_cli_ahap` | `CODEX_BIN`, `CODEX_HOME`, `AGENT_HERDER_HUMAN_STOP_STORE`, `CODEX_QUOTA_POLICY` (все абсолютные) | Без аргументов. Альтернатива `codex_ahap` требует 5 позиционных аргументов и один инстанс; для реестра на харнесс неудобна. |
| claude | `herder_claude_ahap` | `ENABLE_CLAUDE_SDK` = `false` (или `0`/`no`) | Значение инвертировано: `cli_selected` принимает только `0`/`false`/`no`. Иначе кандидат не создаётся (`InvalidConfig`), и `serve()` отказывает. Прочее окружение не проверено. |
| opencode | `herder_ahap_opencode` | `AHAP_HOST_ID`, `AHAP_INSTANCE_ID`, `OPENCODE_URL` (обязательны); `OPENCODE_SERVER_PASSWORD`, `OPENCODE_SERVER_USERNAME`, `AHAP_EVENT_DELIVERY` (опционально) | `OPENCODE_URL` — адрес уже запущенного сервера OpenCode. |
| zcode | `herder_zcode_ahap` | `AHAP_ZCODE_TRANSPORT=official-server`, `AHAP_ZCODE_CWD` (абсолютный); `AHAP_ZCODE_CREATE_MODEL` (опционально) | В реестр не вносить: запускается профилем владельца, см. «Переключение ZCode». |
| hermes | `herder_hermes_ahap` | `HERMES_AHAP_STATE` (путь); `HERMES_AHAP_MODE`, `AGENT_RESUME_HERMES_ENDPOINT` (по умолчанию `http://127.0.0.1:18791`), `AGENT_RESUME_HERMES_TOKEN`, `HERDER_HOST_ID` | Токен — только через окружение сервиса, не в репозитории. |
| qoder | `herder_qoder_ahap` | `HOME` или `<DIR>` каталога сессий; `QODER_MODEL` (опционально); `HERDER_HOST_ID` (опционально) | Точные имена `dir`/`bin_key` зависят от режима (`qoder_port/runtime.rs`); не проверено на стенде. |
| minimax-code | `herder_ahap_minimax` | `MINIMAX_DATA_DIR` (или `MAVIS_DATA_DIR`, или `$HOME/.minimax`); `MINIMAX_CODE_CONTROL_MANIFEST`, `MINIMAX_CODE_RUNTIME_DB` (опционально); `HERDER_HOST_ID` | Бинарь — read-порт (`minimax_code/read/port.rs`). Отправка сообщений у него не заявлена (см. `adapter_profile.rs` тесты). |
| fast-agent | `herder_native_stdio --harness fast-agent --node N --instance I` | `FAST_AGENT_HOME` и `FAST_AGENT_BIN` (обязательны, абсолютные пути) | В реестр не вносить: запускается профилем владельца. Установка и отмена: [fast-agent-worker.md](../fast-agent-worker.md). Старые истории только для чтения: `kind` `fast-agent-archive`. |
| acp | `herder_acp_ahap` | `HOST_ID` (опционально); `ACP_HUMAN_DB` и `ACP_HUMAN_SCOPES` (вместе, для permissions) | Без обеих переменных permissions не работают. |

Пример записи для qoder (заглушки):

```json
[
  {
    "harness": "qoder",
    "command": "/ABS/PATH/TO/herder_qoder_ahap",
    "env": {
      "QODER_DIR": "/ABS/PATH/TO/qoder-home",
      "HERDER_HOST_ID": "<host-id>"
    }
  }
]
```

Rust AHAP-бинарь есть у всех харнессов таблицы (`herder_zcode_ahap`, `herder_claude_ahap`, `herder_codex_cli_ahap`, `herder_ahap_opencode`, `herder_hermes_ahap`, `herder_qoder_ahap`, `herder_ahap_minimax`, `herder_acp_ahap`; Codex — через `herder_codex_cli_ahap`). Ни один бинарь в этой работе не собирался и не запускался; сведения взяты из `serve()` и чтения окружения в коде (**не проверено на стенде**).

### Переключение ZCode с TS-раннера на Rust

TS-адаптер ZCode и его раннер удаляются PR, который вливается только после этого переключения. После удаления `adapter_backend = ts` для zcode не существует: откат описан в разделе 6.

Бинарь `herder_zcode_ahap` лежит в релизном архиве CI рядом с `herder_native_stdio`. Положи его в неизменяемый каталог релиза: путь канонический, каталоги-предки не доступны на запись группе и остальным.

В защищённом профиле владельца ZCode (сначала копия файла для отката):

1. `owner.executable` = путь к `herder_zcode_ahap`; ключ `owner.ahap_script` удалить.
2. Из `owner.ahap_env` удалить `AHAP_ZCODE_SERVER_NODE` и `AHAP_ZCODE_SERVER_ENTRY`: в режиме `official-server` раннер их отвергает.
3. Не добавлять `AHAP_ZCODE_STATE_DIR`, `AHAP_ZCODE_LEASE_GENERATION`, `AHAP_HOST_ID`: их задаёт владелец при каждом старте, профиль с ними не откроется.
4. `owner.cwd` и `AHAP_ZCODE_CWD` = каталог, открытый в ZCode как проект. В `owner.cwd` создаётся сессия; иначе создание отказывает: «каталог … не открыт как проект ZCode».
5. Остальные поля не менять. Перезапустить сервис.

Профиль владельца неизменяемый: правленую копию кладут рядом под именем по содержимому (`profile-<instance>-<sha256 содержимого>.json`, режим 0400) и подставляют в список `--trusted-owner-profile` вместо старой. Обычный rollout отвергает такую замену (`process_pair_public_configuration_changed`); её разрешает явный флаг `--swap-owner-profile СТАРЫЙ=НОВЫЙ`. Флаг принимает только названную пару: старый путь есть в текущем списке, имя нового совпадает с хэшем его содержимого, instance в обоих профилях один и тот же, оба файла приватные. Остальные профили и настройки запуска остаются неизменными, с `--add-owner-profile` флаг не сочетается. Автооткат возвращает прежний drop-in, а с ним и старый профиль.

Проверка в журнале: `owner writer lease claimed generation=N`, затем `owner writer lease ready generation=N`. Строка `serving reads only` или `sends stay closed` называет причину, по которой запись закрыта; чтение при этом работает.

Откат: вернуть копию профиля и перезапустить сервис. Каталог `adapter-lease` рядом с базой профиля оставить: в нём журнал отправок.

## 4. Проверка, что регистрация сработала

1. Лог при первом resolve харнесса в процессе (после подключения `resolve_logged`):
   `adapter backend resolved: {"harness":"<harness>","requested":"default|explicit","backend":"rust|ts","reason":"..."}`.
   Ожидаемое значение после регистрации: `backend":"rust"`, `reason":"default_rust"` (или `explicit`, если профиль задал `adapter_backend`). Если видно `fail_open_no_candidate`, запись не принята, бинарь не запустился или `command` не абсолютный. Строка пишется один раз на харнесс за запуск процесса, не на каждый запрос.
2. `discover_instances` (инструмент agent-herder): экземпляр харнесса должен быть виден (**вывод не проверено в коде**: поле с бэкендом может отсутствовать).
3. Не логировать и не копировать значения переменных окружения: в логе их нет, и проверка не требует их показывать.

## 5. Чек-лист приёмки по харнессу

Порядок внутри каждого харнесса одинаковый:

1. **Точное чтение**: `getSession` по известному id возвращает запись с тем же `harness` и `hostId`.
2. **Один ход**: отправить одно сообщение, дождаться ответа ассистента.
3. **Стоп**: остановить ход (`stopTurn`), проверить статус.
4. **Перезапуск**: перезапустить сервис herder, повторить шаг 1. Экземпляр должен быть виден и читаться.

Для каждого харнесса фиксировать: дату, host-id, строку лога, результат шагов 1–4. Номер сессии и id записывать как плейсхолдеры в PR или отчёт, не в публичный текст.

## 6. Откат

- Быстрый откат: удалить запись харнесса из `AGENT_HERDER_EXTERNAL_ADAPTERS` (или очистить переменную) и перезапустить сервис. Маршрут вернётся к старому (TS) пути.
- Точечный откат для одного профиля: установить `adapter_backend` = `ts` в профиле харнесса. Явный `ts` имеет приоритет над кандидатом. Для zcode после удаления TS-адаптера этот путь закрыт: откат = вернуть сохранённую копию профиля и предыдущий релиз с TS-раннером.
- Перед откатом сверить, что в процессе не идёт ход: откат не должен прерывать чужую отправку.

## 7. Рекомендуемый порядок приёмки

Порядок выбран по числу внешних зависимостей. Это рекомендация, не проверенный план (**не проверено на стенде**):

1. acp (`HOST_ID`, без permissions).
2. hermes (нужен локальный endpoint Hermes).
3. qoder.
4. minimax-code (read-порт).
5. fast-agent (сначала режим чтения).
6. opencode (нужен запущенный сервер OpenCode).
7. codex (`herder_codex_cli_ahap`, четыре абсолютных пути).
8. claude (отдельно проверить инвертированный `ENABLE_CLAUDE_SDK`).
9. zcode: только после появления Rust AHAP-бинаря.

Каждый харнесс принимается отдельно по чек-листу из раздела 5. Следующий начинать только после успешного шага 4 предыдущего.
