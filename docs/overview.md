# Что умеет herder

Herder (BezHarness, репозиторий `agent-herder`) видит сессии всех ИИ-агентов на ваших машинах и управляет ими из одного места: создаёт, читает, пишет в них, будит, останавливает и передаёт работу между ними. Агенты разных программ работают через один и тот же набор команд.

Коротко, на три страницы: [что умеет пастух](guide.ru.md) ([English](guide.md)). Здесь — все инструменты по группам и правила плана.

Пользоваться им можно тремя способами:

- **веб-панель**: Новый, Чаты, Вопросы, Дела, Процессы, Расписание, Поиск, Машины, Статистика, Лимиты, Журнал, Проекты, Настройки;
- **MCP** (`/mcp`): те же возможности для агентов, список инструментов ниже;
- **команды в сессии**: `/autopilot` и `/goal`; в веб-чате `/workflow ID` открывает рядом с чатом граф запуска с текущим шагом и дочерними сессиями. Граф обновляется по событиям, команда не отправляется модели. ID виден при открытии запуска на странице «Процессы».

## Функции

| Что | Как это работает | Подробнее |
| --- | --- | --- |
| Сессии | Единый список чатов со статусом, историей, поиском, детьми и экспортом | [sessions-and-history](system/sessions-and-history.md) |
| Доставка сообщений | Сообщение попадает в нужный чат один раз. Повтор с тем же ключом не отправит второе, итог лежит в квитанции | [delivery](system/delivery.md) |
| Колбэки и ожидания | Сессия засыпает и просыпается по таймеру, концу другой сессии, запуску workflow или процессу | [canonical-waits](canonical-waits-and-resume.md) |
| Автовозобновление | Продолжает ход, оборванный ошибкой, лимитом или перезапуском | [recovery](system/recovery.md) |
| Автопилот и цели | После каждого хода решает, продолжать ли работу, и ведёт её к цели | [autopilot](autopilot.md) |
| Workflow | Сохранённые сценарии на TypeScript с шагами, повторами, расписанием и вопросами человеку | [workflow-native-exec](workflow-native-exec.md), [cadence](cadence-scheduler.md) |
| Лимиты и модели | Остатки лимитов по аккаунтам, запасная модель, передача работы при лимите | [models-and-routing](system/models-and-routing.md), [limit-handoff](limit-handoff.md), [account-move](account-move.md) |
| Общая почта, цели, память проекта | Агенты переписываются по темам, показывают цели, разбирают общий список дел темы, хранят факты о проекте | инструменты `mailbox_*`, `goal_*`, `project_memory_*` |
| Общие ресурсы | `resource_acquire` (занять, продлить, встать в очередь), `resource_status` (посмотреть, что есть и кем занято), `resource_lease_release` (освободить, выйти из очереди) |
| Вопросы человеку и разрешения | Вопрос агента доходит до владельца, ответ возвращается в ту же сессию | [human-requests](system/human-requests.md) |
| Остановка | Стоп от человека держится, автоматика его не обходит | [stop-and-permissions](system/stop-and-permissions.md) |
| Несколько машин | Один центральный herder, сессии живут на своих машинах | [fleet-routing](system/fleet-routing.md) |
| Нагрузка | Отдельная программа `loadwatch` показывает, кто грузит машину | [load-watch](load-watch.md) |
| Утечки ключей | Отдельная программа `leakwatch` проверяет каждый пуш на GitHub: нет ли в нём ваших ключей | [leak-watch](leak-watch.md) |
| Выкат | Одна команда `herder-rollout` ставит зелёный main, проверяет его и умеет вернуть прежний | [rollout](rollout.md) |

**Какие агенты подключаются.** В коде есть адаптеры Codex, OpenCode, Claude Code, claude.ai и DeepSeek (нативные адаптеры Rust), ZCode, ChatGPT и Z.ai через браузер, Hermes, Qoder, Fast Agent, MiniMax Code и любой агент по ACP. Новый подключается отдельным процессом по [протоколу AHAP](external-adapter-protocol.md). Что подключено на конкретной установке и что умеет каждый, отвечает `discover_instances`.

## Инструменты MCP

| Группа | Инструменты |
| --- | --- |
| Что есть вокруг | `discover_instances` (с kind: nodes — узлы, projects — проекты), `discover_models`, `discover_model_quotas`, `extension_list` (подключённые MCP и скиллы), `extension_set` (подключить или отключить их; OpenCode, ChatGPT, Codex и ZCode — у Codex и ZCode правятся их собственные файлы пользователя и проекта), `account_list` |
| Найти и прочитать сессию | `session_list`, `session_inventory`, `session_status`, `session_messages` (с last_assistant: true — только последний ответ), `session_attachment`, `session_context`, `session_resolve`, `session_export`, `search_sessions` (по названию), `search_transcripts` (по тексту; с `session_ref` внутри одной сессии; с `from`/`to` — кто и что делал в эти часы) |
| Создать и вести сессию | `session_create`, `session_create_cloud`, `session_register`, `session_set_settings`, `session_set_workspace`, `session_stop`, `session_resume`, `session_archive` (с archived: false — вернуть из архива) |
| Написать | `deliver_message`, `deliver_receipt` |
| Дождаться | `wait_register` (разбудить потом), `wait_await` (ждать сейчас) |
| Следить | `watch_status` (что требует внимания: зависшие, квоты) |
| Workflow: сценарии | `workflow_list`, `workflow_get` (с show: revisions или automations — версии или правила), `workflow_save`, `workflow_delete`; блоки — те же инструменты с kind: block |
| Workflow: запуски | `workflow_run`, `workflow_runs` (с jobs: true — фоновые задания, коротко), `workflow_status`, `workflow_cancel` (оба с job_id — для задания), `workflow_resume` (с answer — ответить на вопрос запуска), `workflow_artifact`, `workflow_automation_update`, `workflow_state_list`, `workflow_state_set` (с delete: true — удалить) |
| Почта, цели, память | `mailbox_read`, `mailbox_post`, `mailbox_list`, `mailbox_join`, `mailbox_share` (без topic — ссылка, чтобы создать тему), `goal_set`, `goal_list` (без темы — краткий вид), `progress_show` (окошко с прогрессом прямо в чате), `project_memory_read`, `project_memory_write` |
| Общие ресурсы | `resource_acquire` (занять, продлить, встать в очередь), `resource_status` (посмотреть, что есть и кем занято), `resource_lease_release` (освободить, выйти из очереди) |
| Человек | `human_request_create`, `human_request_get`, `human_request_resolve`, `human_request_resolve_interactive`, `permission_get`, `permission_respond` |
| Настройки | `config_get`, `config_set` |

Тест каталога сверяет эту таблицу с кодом: новый инструмент без строки здесь не пройдёт CI.

Старые имена (объединённые с соседями, правила `automation_*`, наблюдение за сессиями) убраны из списка в январе 2027: до 5 апреля 2027 они ещё отвечают и называют замену в поле `deprecated`. Таблица замен — в коде, `crates/herder/src/mcp/catalog/flat_rows_retired.rs`.

### План из общих дел

Большую работу разложите на общие дела темы (`goal_set` с `id` и `text`). У дела есть три поля плана:

- `after`: какие дела закрыть раньше. Пока они открыты, дело никому не предлагают. Когда закрыто последнее, исполнитель получает письмо «можно начинать» с итогами предыдущих дел, а закрывший видит освободившиеся дела в поле `released`.
- `size`: `S` рутина, `M` понятная работа, `L` трудное или неясное.
- `gain`: зачем оно. `owner`: результат заметит владелец. `upkeep` (если не указано): herder продолжает работать. `tidy`: лучше станет только код, его тесты или тексты, например нарезка файла.

Порядок и параллельность herder выводит сам: первым идёт дело с большей пользой (`owner`, `upkeep`, `tidy`), среди равных начало самой длинной цепочки. Дело, которого ждёт более полезное, считается таким же полезным. Ошибка в плане работу не останавливает: неизвестное дело и круг никого не держат, об этом скажет `hint`. Дело можно взять и раньше срока.

## Как убираем старое

1. Новый инструмент добавляем, только если его не покрывает существующий. Число видимых инструментов ограничено тестом (`MAX_ADVERTISED_TOOLS`, сейчас 63, и список уже на пределе).
2. Лишний инструмент переносим в `crates/herder/src/mcp/catalog/flat_rows_retired.rs`. Он сразу пропадает из списка, но старые клиенты могут звать его по имени до даты `remove_after` (обычно 90 дней); если ответ структурный, в нём есть поле `deprecated` с заменой и датой.
3. Любой другой устаревший код помечаем комментарием `REMOVE_AFTER(ГГГГ-ММ-ДД): что удалить и чем заменено`.
4. `scripts/check_remove_after.py` проверяет даты на каждом PR: за 14 дней предупреждает, со следующего дня после даты PR красный, пока старое не удалят. Срочное исправление проходит с меткой `expired-ok`. На выпуск и на `main` проверка не влияет.

Вызовы собственных частей herder (панель, хуки, другие машины) лежат в `flat_rows_internal.rs`: они работают по имени, в списке их нет.
