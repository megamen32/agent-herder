# Что умеет herder

Herder (BezHarness, репозиторий `agent-herder`) видит сессии всех ИИ-агентов на ваших машинах и управляет ими из одного места: создаёт, читает, пишет в них, будит, останавливает и передаёт работу между ними. Агенты разных программ работают через один и тот же набор команд.

Пользоваться им можно тремя способами:

- **веб-панель**: чаты, задачи, расписание, квоты, логи, настройки;
- **MCP** (`/mcp`): те же возможности для агентов, список инструментов ниже;
- **команды в сессии**: `/autopilot` и `/goal`.

## Функции

| Что | Как это работает | Подробнее |
| --- | --- | --- |
| Сессии | Единый список чатов со статусом, историей, поиском, детьми и экспортом | [sessions-and-history](system/sessions-and-history.md) |
| Доставка сообщений | Сообщение попадает в нужный чат один раз. Повтор с тем же ключом не отправит второе, итог лежит в квитанции | [delivery](system/delivery.md) |
| Колбэки и ожидания | Сессия засыпает и просыпается по таймеру, концу другой сессии, запуску workflow или процессу | [canonical-waits](canonical-waits-and-resume.md) |
| Автовозобновление | Продолжает ход, оборванный ошибкой, лимитом или перезапуском | [recovery](system/recovery.md) |
| Автопилот и цели | После каждого хода решает, продолжать ли работу, и ведёт её к цели | [autopilot](autopilot.md) |
| Workflow | Сохранённые сценарии на TypeScript с шагами, повторами, расписанием и вопросами человеку | [workflow-native-exec](workflow-native-exec.md), [cadence](cadence-scheduler.md) |
| Квоты и модели | Остатки лимитов по аккаунтам, запасная модель, передача работы при лимите | [models-and-routing](system/models-and-routing.md), [limit-handoff](limit-handoff.md) |
| Общая почта, цели, память проекта | Агенты переписываются по темам, показывают цели, разбирают общий список дел темы, хранят факты о проекте | инструменты `mailbox_*`, `goal_*`, `project_memory_*` |
| Общие ресурсы | `resource_acquire` (занять, продлить, встать в очередь), `resource_status` (посмотреть, что есть и кем занято), `resource_lease_release` (освободить, выйти из очереди) |
| Вопросы человеку и разрешения | Вопрос агента доходит до владельца, ответ возвращается в ту же сессию | [human-requests](system/human-requests.md) |
| Остановка | Стоп от человека держится, автоматика его не обходит | [stop-and-permissions](system/stop-and-permissions.md) |
| Несколько машин | Один центральный herder, сессии живут на своих машинах | [fleet-routing](system/fleet-routing.md) |
| Нагрузка | Отдельная программа `loadwatch` показывает, кто грузит машину | [load-watch](load-watch.md) |
| Утечки ключей | Отдельная программа `leakwatch` проверяет каждый пуш на GitHub: нет ли в нём ваших ключей | [leak-watch](leak-watch.md) |
| Выкат | Одна команда `herder-rollout` ставит зелёный main, проверяет его и умеет вернуть прежний | [rollout](rollout.md) |

**Какие агенты подключаются.** В коде есть адаптеры Codex, OpenCode, Claude (включая сессии claude.ai), ZCode, ChatGPT и Z.ai через браузер, Hermes, Qoder, MiniMax Code. Новый подключается отдельным процессом по [протоколу AHAP](external-adapter-protocol.md). Что подключено на конкретной установке и что умеет каждый, отвечает `discover_instances`.

## Инструменты MCP

| Группа | Инструменты |
| --- | --- |
| Что есть вокруг | `discover_nodes`, `discover_instances`, `discover_models`, `discover_projects`, `discover_model_quotas`, `extension_list` (подключённые MCP и скиллы), `extension_set` (подключить или отключить их), `account_list` |
| Найти и прочитать сессию | `session_list`, `session_inventory`, `session_status`, `session_messages`, `session_last_assistant`, `session_attachment`, `session_context`, `session_resolve`, `session_export`, `search_sessions` (по названию), `search_transcripts` (по тексту; с `session_ref` внутри одной сессии; с `from`/`to` — кто и что делал в эти часы) |
| Создать и вести сессию | `session_create`, `session_create_cloud`, `session_register`, `session_set_settings`, `session_set_workspace`, `session_stop`, `session_resume`, `session_archive`, `session_unarchive` |
| Написать | `deliver_message`, `deliver_receipt` |
| Дождаться | `wait_register` (разбудить потом), `wait_await` (ждать сейчас) |
| Правила пробуждений | `automation_list`, `automation_get`, `automation_create`, `automation_update`, `automation_pause`, `automation_delete`, `automation_cancel_execution` |
| Следить | `watch_list`, `watch_status`, `watch_pin`, `watch_unpin`, `watch_mark_reported` |
| Workflow: сценарии | `workflow_list`, `workflow_get`, `workflow_save`, `workflow_delete`, `workflow_revisions`, `workflow_block_list`, `workflow_block_get`, `workflow_block_save` |
| Workflow: запуски | `workflow_run`, `workflow_runs`, `workflow_status`, `workflow_cancel`, `workflow_resume`, `workflow_answer`, `workflow_artifact`, `workflow_automations`, `workflow_automation_update`, `workflow_state_list`, `workflow_state_set`, `workflow_state_delete` |
| Фоновые задания | `job_list`, `job_get`, `job_cancel` |
| Почта, цели, память | `mailbox_read`, `mailbox_post`, `mailbox_list`, `mailbox_join`, `mailbox_share`, `mailbox_invite`, `goal_set`, `goal_list`, `project_memory_read`, `project_memory_write` |
| Общие ресурсы | `resource_acquire` (занять, продлить, встать в очередь), `resource_status` (посмотреть, что есть и кем занято), `resource_lease_release` (освободить, выйти из очереди) |
| Человек | `human_request_create`, `human_request_get`, `human_request_resolve`, `human_request_resolve_interactive`, `permission_get`, `permission_respond` |
| Настройки | `config_get`, `config_set` |

Тест каталога сверяет эту таблицу с кодом: новый инструмент без строки здесь не пройдёт CI.

### План из общих дел

Большую работу разложите на общие дела темы (`goal_set` с `id` и `text`). У дела есть три поля плана:

- `after`: какие дела закрыть раньше. Пока они открыты, дело никому не предлагают. Когда закрыто последнее, исполнитель получает письмо «можно начинать» с итогами предыдущих дел, а закрывший видит освободившиеся дела в поле `released`.
- `size`: `S` рутина, `M` понятная работа, `L` трудное или неясное.
- `gain`: зачем оно. `owner`: результат заметит владелец. `upkeep` (если не указано): herder продолжает работать. `tidy`: лучше станет только код, его тесты или тексты, например нарезка файла.

Порядок и параллельность herder выводит сам: первым идёт дело с большей пользой (`owner`, `upkeep`, `tidy`), среди равных начало самой длинной цепочки. Дело, которого ждёт более полезное, считается таким же полезным. Ошибка в плане работу не останавливает: неизвестное дело и круг никого не держат, об этом скажет `hint`. Дело можно взять и раньше срока.

Кому давать дело каждого размера, решает настройка «Модели по размеру дела» (Настройки или файл `~/.local/state/agent-herder/channels/worker-models.json`): общие списки S, M и L, первый в списке пробуется первым. Проект может заменить любой список своим или запретить модели по части названия, например `GPT`. Проект здесь это тема списка дел. Настройка действует сразу, без перезапуска; `goal_list` показывает подходящие модели в поле `models` у дел с размером. Строка «Где запускать» связывает название с экземпляром и моделью, папка проекта задаёт рабочий каталог: из них `goal_list` собирает поля `route` и `folder`, готовый маршрут для `ask` в workflow.

Раздаёт дела программа без модели. Решает herder (`coordination/hand_out.rs`): `goal_list` с `start` отвечает, что начать сейчас и с каким заданием, `goal_set` с `answer` закрывает дело, поднимает размер на шаг или возвращает дело автору. Носит задания и ответы workflow `example.hand-out`; сохраните его копию под своим именем, и он пойдёт раз в минуту по всем темам, кроме отключённых в настройках (`projects.<topic>.handOut: false`). Явный запуск по имени темы работает и при выключенной раздаче. Папка выбирается по порядку: настройка проекта, абсолютный `cwd` из `goal_set`, единственная папка OpenChamber с такой темой. Если свободное дело с размером запустить нельзя, `goal_list` и `goal_set` объяснят причину в `notStarted`. `parallel` ограничивает число дел в работе отдельно для каждого проекта (по умолчанию 5, минимум 1); `projects.<topic>.parallel` заменяет общий лимит для одной темы. `off` отключает модели по точному имени во всех проектах, сохраняя их места в списках. К списку дел workflow обращается через `herder()` внутри движка, без GPT Admin и его очереди. Нет ответа исполнителя: дело возвращается автору и второй раз не запускается, потому что первый исполнитель может ещё работать. Дело без размера программа не трогает, поэтому последнее дело плана («проверить всё вместе») оставьте без размера и назначьте себе: письмо будит автора только о конце цепочки, а не о каждом шаге. Настройка «Убирать законченные чаты в архив» задаёт срок тишины (никогда, 1 час, 6 часов или сутки) перед архивированием созданных workflow сессий. Активное, заблокированное или ожидающее проверок дело сохраняет чат; архивированный чат можно продолжить, и после этого срок тишины считается заново. Мелкие соседние правки собирайте в одно дело: каждый исполнитель заново читает правила и список инструментов. 25.12 четыре правки по минуте работы обошлись отдельными делами в 1,60 $ и 11 минут, одной сессией GPT Astra в 1,16 $ и 4,5 минуты (одно измерение, цены API).

When a worker returns a pushed PR URL in `pr`, `example.hand-out` follows GitHub checks without a model and asks for up to two repairs on the same branch. After three consecutive read failures or 90 minutes, it keeps the item done and records why it stopped following checks.

На странице «Кому раздавать дела» выберите срок в поле «Убирать законченные чаты в архив». В `worker-models.json` это `archiveAfterMinutes`: без поля или при нуле архивирование выключено. Для разданного дела достаточно завершения или отмены, даже если ответ потерялся. В остальных workflow нужен ответ на `ask`. Пока чат занят или после ответа в него написал владелец, herder оставляет чат на месте. Новое сообщение от herder возвращает чат из архива.

## Как убираем старое

1. Новый инструмент добавляем, только если его не покрывает существующий. Число видимых инструментов ограничено тестом (`MAX_ADVERTISED_TOOLS`).
2. Лишний инструмент переносим в `crates/herder/src/mcp/catalog/flat_rows_retired.rs`. Он сразу пропадает из списка, но старые клиенты могут звать его по имени до даты `remove_after` (обычно 90 дней); если ответ структурный, в нём есть поле `deprecated` с заменой и датой.
3. Любой другой устаревший код помечаем комментарием `REMOVE_AFTER(ГГГГ-ММ-ДД): что удалить и чем заменено`.
4. `scripts/check_remove_after.py` проверяет даты на каждом PR: за 14 дней предупреждает, со следующего дня после даты PR красный, пока старое не удалят. Срочное исправление проходит с меткой `expired-ok`. На выпуск и на `main` проверка не влияет.

Вызовы собственных частей herder (панель, хуки, другие машины) лежат в `flat_rows_internal.rs`: они работают по имени, в списке их нет.
