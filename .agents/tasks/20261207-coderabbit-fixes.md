# CodeRabbit fixes, PR 218, and rollout

Дата выдачи: 2026-12-07 MSK

| Исполнитель | Задача | Срок | Доказательство |
|---|---|---|---|
| Lead | Собрать CodeRabbit-предложения из всех PR, включая закрытые, и классифицировать актуальные фиксы | сегодня | список PR, comment/review IDs и решение по каждому |
| Sol | Исправить назначенный набор CodeRabbit-фактов в отдельном worktree | сегодня | commit, targeted RED/GREEN, изменённые файлы |
| Terra | Исправить назначенный набор CodeRabbit-фактов в отдельном worktree | сегодня | commit, targeted RED/GREEN, изменённые файлы |
| Lead | Проверить и влить подтверждённые изменения, включая PR 218, в main | сегодня | merge SHA, checks, clean main |
| Lead | Раскатать ровно установленный commit и проверить живой consumer-path | сегодня | installed identity, rollout receipt, consumer readback |

Статус: CodeRabbit scan завершён, фиксы в работе.

## Скан CodeRabbit

Проверены все 216 PR API-записей репозитория, включая закрытые, и глобальные коллекции issue/review comments. Actionable findings найдены в PR 203, PR 214 и открытом PR 218. PR 202 и PR 204–213, 215–217 содержат только сводки, пропуски или уже принятые ответы без нового actionable fix. Источник списка и comment IDs сохранён в `trash/logs/coderabbit-all-global-20261207.json`.

| PR | Найдено | Решение |
|---|---|---|
| 203 | rollout/security и функциональные замечания в Rust owner, release tooling и тестах | Terra проверяет текущий `main`, исправляет только воспроизводимое |
| 214 | сохранённая вкладка, composer и память получили ответы/исключения; гонка записи `tab_file` оставлена CodeRabbit нерешённой | Terra исправляет гонку |
| 218 | 8 inline findings и архитектурные повторы, часть закрыта промежуточными коммитами | Sol перепроверяет текущий HEAD и исправляет оставшееся |

## Обязательная запись продолжения

Симптом → гипотеза → RED → изменение → RETEST → следующий уровень.

## Callback hooks split — issued 2026-12-07

| Исполнитель | Задача | Срок | Доказательство |
|---|---|---|---|
| Sol | Разложить callback scan на read-хуки состояния и write-хуки доставки/изменения; найти минимальную Rust-архитектуру без полного thread/read на каждый тик; реализовать targeted RED/GREEN, один живой запуск на dev-инстансе, без деплоя | 1 час | commit, тест RED/GREEN, живой результат, список затронутых файлов |
| Terra | Проверить живое подключение Carevio на Mac и вернуть callback-доставку; только чтение/одно обратимое открытие профиля, без сообщений и навигации | 30 минут | статус browser, наличие Claude-вкладки, точная причина если не подключено |
| Lead | Проверить доказательства, затем короткое ревью и интеграция; выкладка только после реального dev-пути и разрешения владельца | после исполнителей | diff, тест, consumer readback |

## Result update 2026-12-07

| Исполнитель | Результат | Доказательство |
|---|---|---|
| Terra | Carevio подключён; вкладка Claude Code присутствует; TGC не затронут | Herder child `28c4ba77cde076474d2f4b31107b926c` completed; live browser check |
| Sol | Prompt delivery was refused after create confirmation; not accepted as running | Herder create reported confirmed session plus `adapter_refused`; no implementation evidence |

## OpenChamber workflow — issued 2026-12-07

| Артефакт | Задача | Доказательство |
|---|---|---|
| `herder-callback-wake-fix` | Исследование → минимальная правка adapter_refused/prompt routing → RED/GREEN → изолированная dev-приёмка; callback не считать механизмом resume остановленного чата без доказанного контракта | `.openchamber/workflows/herder-callback-wake-fix.js`; workflow.check passed |

## Rust-wave workflow follow-ups — issued 2026-12-07 19:26 MSK

Источник: ведущая Rust-волны, OpenChamber `ses_dc0a8f5...`, Herder `session:17894fdb516c8de40d08056dc27abe8f`.

| Исполнитель | Задача | Срок | Доказательство |
|---|---|---|---|
| Lead/Sol | Workflow `mcp()` из `opencode-noticeplace-local` получает `gptadmin_unauthorized`, хотя прямой `gptadmin.exec` из сессии работает. Разобрать auth-контекст; дать read-only доступ для нужных `shell_exec` или понятный штатный auth-путь. Не расширять права без минимального scope | следующий пакет | воспроизведение job `job-4696019b63c8fee4dc7fbe08171c80bd62eb7d541530716ada85ad6d513a550e`; RED/GREEN через workflow |
| Lead/Sol | `deliver()` из workflow в нативную сессию возвращает `session_grant_required`, `effect:none`. Найти и реализовать штатный grant-путь, чтобы workflow-сторож мог будить ведущего; не обходить human-stop и не выдавать гранты шире цели | следующий пакет | воспроизведение job `job-5e4713e5d49d6924b2480e6fff8ea2a4ae1afdc1a1064f58536a901a3767f0fb`; RED/GREEN |
| Terra/Docs | Обновить `example.api`: `ask()` без `instance` выбирает каталог этой инстанции и может вернуть `unsupported_model`; JSON-ответ `ask()` уже разобран в объект, не строка. Добавить рабочий пример с `instance` и проверкой типа результата | следующий пакет | docs diff + workflow acceptance |
