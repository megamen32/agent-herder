# Приёмка: аккаунты проекта и выбор по доле тарифа

31 декабря 2026 года, `roomhacker-server-100`. Приёмка **не пройдена**:
проект с запретом может запустить сессию, если Herder не смог определить
аккаунт. Боевые настройки, сессии и общий список не менялись.

Источники: [W029](https://github.com/megamen32/agent-herder/blob/4f92d0118c5e421b405ef426af73e6fecb9ed72a/WISHES.md#L29),
[W143](https://github.com/megamen32/agent-herder/blob/4f92d0118c5e421b405ef426af73e6fecb9ed72a/WISHES.md#L143),
[W056](https://github.com/megamen32/agent-herder/blob/4f92d0118c5e421b405ef426af73e6fecb9ed72a/WISHES.md#L56),
[W061](https://github.com/megamen32/agent-herder/blob/4f92d0118c5e421b405ef426af73e6fecb9ed72a/WISHES.md#L61),
T01 (Ж1:959, `agent-herder/hand-out-by-plan-share`).

## W029 и W143: изоляция подтвердила отказ и обход

`~/.local/bin/herder-rollout status` показал
`6b9317653b93f257e6d4cbdbf84117a082ecb132` и как запущенную сборку, и как
последнюю зелёную сборку `main`. Сохранённые пробы этой же сборки — отдельный
контур, внешний AHAP-процесс с подставным OpenCode, без настоящего провайдера.
Проект `example-project` разрешал только `gpt/allowed`.

| Действие | Прочитанная квитанция |
| --- | --- |
| `session_create`, основная копия, известный `gpt/disallowed` | `create_not_sent`, причина `account_not_allowed`; `create.effect=none`, `prompt.effect=none` |
| `session_create`, связанная рабочая копия, тот же аккаунт | Тот же отказ, без эффектов |
| `session_resume`, известный запрещённый аккаунт | `adapter_refused`, причина `account_not_allowed`, `effect=none` |
| Маршруты двух дел по `goal_list` | В обеих рабочих копиях одинаковый единственный маршрут `fixture/allowed`; исполнители не стартовали |
| `session_create` из связанной рабочей копии без сопоставления аккаунта | Журнал по `unmapped-worktree-v3`: **`admitted`**, нативный `sesABC`. Начальный ответ `working` не является итогом |

Это не просто неполный прогон. В
[проверке сессий на установленной сборке](https://github.com/megamen32/agent-herder/blob/6b9317653b93f257e6d4cbdbf84117a082ecb132/crates/herder/src/application/scoped_stop/account_limit.rs)
неизвестный экземпляр пропускает проверку `concerns`. Даже при известном
экземпляре [правило аккаунтов](https://github.com/megamen32/agent-herder/blob/6b9317653b93f257e6d4cbdbf84117a082ecb132/crates/herder/src/application/coordination/worker_models/allowed.rs)
пропускает неразрешившееся сопоставление: `refusal` возвращает `None`, а
`takes` допускает его в маршрут исполнителя. Последнее — чтение кода, не
квитанция фактической раздачи. В боевом `accountPlaces` есть только
сопоставления GPT и GLM, в том числе для Codex, ChatGPT, OpenCode, Fast Agent и
Дотов. Claude Web и Claude Code не сопоставлены. Пробы всех программ, в
том числе настоящего запуска исполнителя, не было.

При повторном чтении исходных квитанций обе `route-*` остались `open`:
`fixture/allowed` — модель-кандидат, а не аккаунт запущенного исполнителя.
На установленной сборке
[фильтр раздачи по рабочей папке](https://github.com/megamen32/agent-herder/blob/6b9317653b93f257e6d4cbdbf84117a082ecb132/crates/herder/src/application/coordination/hand_out.rs#L105-L109)
проверяет переданный путь; [проверка сессии](https://github.com/megamen32/agent-herder/blob/6b9317653b93f257e6d4cbdbf84117a082ecb132/crates/herder/src/application/scoped_stop/account_limit.rs#L18-L35)
также учитывает сведения о Git-репозитории рабочей копии. Поэтому маршрут
и квитанцию запуска нужно сверять отдельно. Подключённые напрямую
программы нельзя засчитать по AHAP-пробе: например, у нативного хука
[свой вход и чтение настроек](https://github.com/megamen32/agent-herder/blob/6b9317653b93f257e6d4cbdbf84117a082ecb132/crates/herder/src/application/harness_hook.rs#L230-L259).
Квитанции от этого входа в артефактах нет.

## W056 и W061: снимок есть, сохранение из формы не принято

У двух существующих рабочих копий auto-gram — основной `auto-gram` и
`auto-gram-wt-cabinet-why-waiting-final` — `git rev-parse --git-common-dir`
указывает на один `auto-gram/.git`. Имя репозитория `origin` в обеих —
`AutoFindClient`, а `autofindclient` записан как часть проекта `auto-gram`.
Это подтверждает данные для определения проекта, но не выбор фактического
аккаунта в двух рабочих копиях. Совпадение маршрута проверено только на
подставном проекте выше.

Снимок `~/.local/state/agent-herder/channels/worker-models.json`, проверенный
через `jq`: у `auto-gram`, `telegramauto`, `video_watching` и `account-broker`
записано `exceptAccounts: ["gpt/maha"]`; у `agent-herder` оба списка аккаунтов
пусты. Это живой снимок разных проектов, а не доказательство применения
запрета или записи из формы. Без авторизации `GET /api/settings/worker-models`
вернул HTTP 302 снаружи и 403 на loopback. У текущего прогона не было
предоставленной QA-авторизации; изменение и повторное чтение правила через
форму «Кому раздавать дела» не выполнялись.
В [форме установленной сборки](https://github.com/megamen32/agent-herder/blob/6b9317653b93f257e6d4cbdbf84117a082ecb132/src/web-ui/settings/worker-models.tsx#L299-L316)
выбор аккаунта показан для сервиса с двумя и более известными аккаунтами:
в этом снимке это GPT и GLM. Форма обещает действие во всех программах,
но это сообщение не подтверждает покрытие, а наличие `PUT` в коде не
подтверждает авторизованное сохранение.

В отдельном контуре той же сборки проверен HTTP-путь, которым пользуется
автосохранение формы. Синтетическая учётная запись владельца прошла
настроенный для пробы `forward-auth`, а запрос без неё получил `401`.
Авторизованные `GET → PUT → GET /api/settings/worker-models` вернули
`200 → 200 → 200`: до сохранения у `example-project` не было списка
разрешённых аккаунтов; после сохранения и повторного чтения —
`onlyAccounts: ["gpt/allowed"]`. У `other-project` правило
`exceptAccounts: ["gpt/disallowed"]` и остальные настройки проекта не
изменились. Это проверка API с тестовой авторизацией, не действие через
браузер владельца и не проверка боевого SSO.

Для положительного контроля W056 та же сборка с подставным AHAP OpenCode
v2 приняла два `session_create` с явно заданной `fixture/allowed`. У папок
`example-project` и `second-path` один `git-common-dir`; в журнале
AHAP два вызова `createSession` с разными `cwd`, но с одной моделью.
Записи проверок `tasks/get` завершены, журнал намерений сопоставляет
им два разных нативных ID:

| Рабочая копия | Состояние | Нативная квитанция | Аккаунт по сопоставлению пробы |
| --- | --- | --- | --- |
| `example-project` | `admitted` | `ses259ff413fde3` | `gpt/allowed` |
| `second-path` | `admitted` | `sesdb8cd4295319` | `gpt/allowed` |

Это доказывает запуск с явно выбранным разрешённым аккаунтом в двух
тестовых рабочих копиях, а не автоматический выбор настоящего аккаунта
GPT или запуск исполнителя. Боевой процесс не перезапускался.

## T01: живой список не задаёт требуемый сценарий

У `agent-herder` нет своего списка сложных дел; общий порядок в снимке:

1. ChatGPT Dot.
2. GPT Sol, GPT Astra и MiniMax M4 — один уровень.
3. GLM 5.4.

Claude Opus есть среди настроенных исполнителей, но не в этом списке.
В снимке `worker-limits.json` за `17:56:48 UTC` значение `itemPercent` для
Astra — `0.06990763448932882` (около **0,070% тарифа на дело**); для Claude
Opus и MiniMax M4 — `null`, не ноль. Сравнение по абсолютным токенам не
проводилось. Повторный снимок за `18:07:01 UTC` показал те же уровни:
Astra — `0.06981560084157812` (оценка расхода по цене), Opus и MiniMax M4
по-прежнему без `itemPercent`. Квитанции выбора Astra или Opus перед
MiniMax нет.

На запущенном коммите уже есть
[ранжирование по доле тарифа внутри одного уровня](https://github.com/megamen32/agent-herder/blob/6b9317653b93f257e6d4cbdbf84117a082ecb132/crates/herder/src/application/coordination/worker_models.rs#L345-L389):
стоимость нормируется на размер тарифа при наличии данных, а порядок между
уровнями не меняется. Существующий [сценарий ранжирования](https://github.com/megamen32/agent-herder/blob/6b9317653b93f257e6d4cbdbf84117a082ecb132/crates/herder/src/application/coordination/worker_models.rs#L549-L575)
использует подставные лимиты и `Other`, а не MiniMax. Его код и открытый
[#2049](https://github.com/megamen32/agent-herder/pull/2049) не заменяют
боевую настройку уровней и квитанцию раздачи.

## Как повторить приёмку после исправления

Из разрешённой сессии включить запрет в форме для выделенного проекта,
перезагрузить страницу и прочитать правило, затем убедиться, что второй
проект не изменился. Для каждого подключённого харнесса снять квитанции
`create`, `resume` и запуска исполнителя: разрешённый аккаунт работает,
запрещённый отказывает до запуска, неразрешившееся сопоставление не
отправляет запрос. Повторить из двух рабочих копий, сверяя именно аккаунт
в квитанции, а не только запланированный маршрут. Затем поставить Astra
и Opus на один уровень выше MiniMax, проверить доли их тарифов и прочитать
квитанцию раздачи при доступном верхнем уровне.

Первичные артефакты на server-100:
`~/.cache/owner-audit-project-accounts-accept-1lb8li80/`.
Для отказов — `mapped-primary-v3-receipt.json`,
`mapped-worktree-v3-receipt.json`, `mapped-resume-v1-receipt.json`; для
обхода — `durable-intents.json`; для маршрутов —
`isolated-route-readback-receipt.json`. Дополнительные артефакты на той же
машине: `~/.cache/owner-audit-project-accounts-positive-pv40syxh/settings-round-trip.json`
(сохранение и повторное чтение настроек), а в
`~/.cache/owner-audit-project-accounts-positive-rbxeclbg/` — `positive-summary.json`
(оба пути, модель и нативные ID), `allowed-{primary,linked}-receipt.json`
(итоговые квитанции), `processes.json` (боевой PID до и после пробы).
Настройки и дампы сессий в репозиторий не переносились.
