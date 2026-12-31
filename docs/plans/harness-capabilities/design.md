# Убрать хардкоды харнессов из ядра herder

Статус: миграция продолжается. Необъявленные флаги выключены. AHAP-раннеры
объявляют возможности при initialize; для старых локальных привязок есть
совместимый источник данных в `adapters/`. Проверка `scripts/arch-guard.sh`
следит и за `herder-http`, `src/web-ui` и поставляемыми рецептами. Точные
остатки в `scripts/arch-guard/harness-debt.txt` можно только убирать вместе
с соответствующим кодом.

Перед обновлением `hand-out` и `worktree-sweep` сохраните прежние маршруты
проверки через `workflow_state_set` с ключом `reviewRoute` на том же инстансе,
где сохранён рецепт. Ручной запуск может переопределить маршрут через
`args.reviewRoute`. Если нет ни аргумента, ни сохранённого маршрута, проверка
идёт через инстанс самого рецепта. На server-100 прежние значения:

- `hand-out`: `[{"instance":"free","model":"judge","retries":2},{"instance":"opencode-noticeplace-local","model":"opencodex/gpt-6-luna","retries":2}]`
- `worktree-sweep`: `[{"instance":"opencode-noticeplace-local","model":"opencodex/gpt-6-luna","retries":2},{"instance":"claude-code-local","model":"haiku","retries":2}]`

У `ci-repair` маршрут проверки по-прежнему передаётся в `args.reviewRoute`.
Для `focus-group` маршруты передаются в
`args.textRoute` и `args.visualRoute`. Перед обновлением или включением расписания
сохраните разрешённые аккаунты через `workflow_state_set` в состоянии каждой
сохранённой копии: `accounts` (массив строк) для `bezbrowser-chat`, `account`
(строка) для `nightly-live-path`. Для существующих расписаний перенесите в
состояние прежний разрешённый аккаунт до обновления. Cron не передаёт эти
аргументы, а ручной запуск может переопределить их через `args.accounts` или
`args.account`. Рецепты не подставляют аккаунт другой установки.
У `daily-check` можно задать `args.ownerInstance`
для области проверок и `args.mcpClientConfig` для отдельной пробы `tools/list`.

Кабинет показывает управление очередью по `controlCapabilities.queueProcessing`.
На запись HTTP ещё раз сверяет декларацию точного владельца сессии, а не
похожий адаптер на другом узле. Старый нативный мост объявляет флаг только
когда он подключён. Кабинет читает формат истории из ответа, не определяет
его по названию среды. Для нового профиля среду нужно указать явно; реестр
разрешает новый идентификатор при явном подключении и не выдаёт ему права
или методы, которых нет в настройке и ответе `initialize`.

Правило владельца: в ядре НИ ОДНОГО ветвления по имени харнесса/адаптера. herder -> adapters, не наоборот.
Поведение = capabilities, которые объявляет адаптер (AHAP) + runtime settings (config_get/set, per-session settings).

## Инвентаризация (grep по crates/herder/src, не тесты): ~156 мест
- src/bin/herder_native_stdio/* : 46 (owner_opencode 13, scoped_profile 11, owner_callbacks 5, zcode 3, ...)
- src/application/* : 54 (launcher_read 12, launcher_mutation 7, model_quotas 7, launcher_quota 6, launcher_cold 6, launcher_models 4, launcher_admission 4, launcher_settings 3, scoped_stop/* 6)
- src/adapters/* : 23+ (ahap_opencode.rs 21 - это сам адаптер-слой, но тоже должен идти по capabilities, не по имени)
- domain: recovery.rs:27 (turn_id по "codex"), adapter.rs:336 (chatgpt userio_preclick)
- workflows.rs:502, 4669, 5608; deferred/mod.rs:182; watchdog (chatgpt) x2; import_waits.rs
- Отдельно: LLM-судья/автопилот session_autopilot/policy.rs:85-86 (`harness == "codex"`, ingress "codex-stop-hook-v1").
Полный список с file:line: inventory-raw.txt.

## Модель
Адаптер объявляет в capabilities (handshake AHAP), примеры флагов:
- stop_hook (ingress_id: строка от адаптера) - есть хук остановки хода, судья/автопродолжение применимы
- single_turn (Instant): один ход за раз, автопилот сам продолжает сессию
- queue_native / cold_queue, native_interrupt, scan_workspaces, quota_provider (kind), browser_transport, id_kind для recovery (turn_id/thread_id), fallback_allowed, attachments_inline ...
Ядро: `fn decide(caps: &Caps, settings: &Settings, snapshot) -> Decision` - чистые функции, юнит-тест на каждую. Не объявлена capability = она false (адаптер этого не умеет). Никаких предупреждений и human_request: это обычное значение по умолчанию. Обязательность набора capabilities проверяется один раз при handshake AHAP (нет блока capabilities = адаптер несовместим с контрактом, видно сразу при подключении), а не в каждом месте решения.
Runtime settings: config + per-session (напр. autopilot.judge=on/off, mode), НЕ имя харнесса.
Миграция: адаптеры (ahap_contract) получают поля caps; для существующих харнессов caps задаются В АДАПТЕРЕ/его манифесте (там имя допустимо). Ядро читает только caps.
arch-guard в CI: запрещает литералы имён харнессов в ядре (allowlist сокращается до нуля).
