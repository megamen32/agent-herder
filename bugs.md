# Обнаруженные дефекты

## 2026-11-28: scoped tools/list на follower GPTAdmin не видит локальный child

- **Симптом.** Автозапуск Agent Herder на server100 проходил initialize, но tools/list возвращал `child schema owner unavailable` с `peer destination does not own the requested local executor`. Установленный GPTAdmin: build1180, commit61ce0778, режим owner_local; server100 follower, writer44.
- **Воспроизведение.** Штатный защищённый availability credential и `POST http://127.0.0.1:9001/server/shell-roomhacker-server-100-agentherder/mcp` с tools/list. Прямой `POST /mcp-relay/tools` с `X-Gptadmin-Node-Hop: 1` и target `mcp:shell:roomhacker-server-100:AgentHerder` также возвращает502. Учётные данные в журнал не выводятся.
- **Причина.** Локальный approved/pinned executor в registry_state.json на100 не содержит mcp_agents. `quorumLocalChildSchemaRequest` требует child в локальном exposed catalog. Полученный от writer запрос схемы поэтому снова отправляется writer, где защитный guard правильно отказывает: writer не владеет executor100. Физический s100-node endpoint ведёт на правильный узел, это подтверждено совпадающим node_id в /healthz.
- **Локальное исправление Herder.** Boot helper использует штатный `/mcp` → `exec` → `control:roomhacker-server-100.mcp_tools(ref=AgentHerder)`. Тем же availability credential этот путь возвращает полный каталог установленного Rust child; проверяются завершённый ответ, полнота схемы и обязательные discover/session/stop. Guards, политика доступа и GPTAdmin runtime не меняются.
- **Открытая задача GPTAdmin.** Согласовать авторизованный каталог локального embedded executor с классификацией forwarded child schema. Исправление самого scoped маршрута требует отдельного изменения и релиза GPTAdmin; не ослаблять проверку physical owner.

## 2026-11-20 — тестовый набор Agent Herder красный вне изменений лимита Codex

- **Симптом.** `npx vitest run --root . --config vitest.config.ts` в рабочем дереве `codex/native-autorecovery` падает во многих файлах, не связанных с лимитом Codex: `tests/planner-route-notice.test.ts` (5), `tests/codex-resume-receipt.test.ts` (9), `tests/autopilot-core.test.ts` (17), `tests/unfinished-session-launcher-title-idempotence.test.ts` (10), `tests/recovery-admission.test.ts` (9) и другие.
- **Воспроизведение.** Выполнить команду выше в `/home/roomhacker/.codex/worktrees/codex-autorecovery/agent-herder` без изменений в `src/` и `tests/codex-*.test.ts` (проверено через `git stash`): падает тот же набор файлов и то же число тестов (48 файлов, 239 тестов).
- **Контекст.** Обнаружено при проверке исправления лимита Codex: зелёными остаются только изменённые файлы, полный набор был красным до изменений. Не использовать полный прогон как критерий приёмки этого исправления; сравнивать состав падений до и после.

## 2026-11-20 — устаревшая фикстура теста отказа лимита не доходила до проверки отказа

- **Симптом.** `tests/codex-quota-guard.test.ts` («a refused resume is not submitted and must not be replayed») падал: `resumeSession` отказывал раньше проверки лимита с «Codex thread resume requires a saved model provider», потому что фикстура не отдавала сохранённый провайдер треда.
- **Воспроизведение.** Запустить `npx vitest run --root . --config vitest.config.ts tests/codex-quota-guard.test.ts` на вершине `2567f2fe` без правок: тест падает с ожиданием `notSubmitted:true`, а фактически приходит ошибка провайдера.
- **Контекст.** Обнаружено при исправлении области лимита для кастомного провайдера; поведение продукта (отказ без сохранённого провайдера) намеренное, исправлена фикстура теста.

## 2026-11-20 — пустые служебные ссылки Codex ломали `git fetch` общего репозитория

- **Симптом.** `git fetch origin main` в общем checkout Agent Herder завершался с `fatal: bad object refs/codex/turn-diffs/captures/…/base` и «не отправил все необходимые объекты», из-за чего проверка главной ветки релиза (`deploy/fleet/main_guard.py`) не могла обновить `origin/main` и отказывала в выкатке.
- **Воспроизведение.** Проверить размер файлов ссылок: `.git/refs/codex/turn-diffs/captures/1795141019370/51b4951b-d158-446b-b18d-24ed902d0229/base` и `.git/refs/codex/turn-diffs/captures/1795141275506/752c0047-1b11-474f-91b2-f09ca8219b99/base` были пустыми файлами нулевой длины, созданными 20.11 в 05:16 и 05:21.
- **Контекст.** Обнаружено при выкатке исправления лимита Codex. Пустые файлы ссылок удалены (данных в них не было), после этого `git fetch origin +refs/heads/main:refs/remotes/origin/main` проходит. Остальные 14 ссылок `refs/codex/turn-diffs/*` сохранены.

## 2026-11-16 — wrapper session_info не повторяет прямой MCP readback

- **Симптом:** подключённый wrapper-вызов mcp__agent_herder__session_info для существующей OpenCode-сессии ses_eac7ce778ffeFIOQrMsi8BFRzl возвращает fleet_session_native_not_ready.
- **Воспроизведение:** вызвать wrapper с sessionId, harness=opencode, hostId=roomhacker-server-100, view=compact или view=messages.
- **Фактический результат:** тот же запрос через обычный Streamable HTTP MCP-клиент к установленному 127.0.0.1:18787/mcp успешно возвращает session.id с exact ses_; поиск по этому идентификатору также возвращает ту же сессию.
- **Контекст:** live Herder и installed artifact работают; проблема относится к wrapper-маршруту/его native-readiness preflight. До отдельного исправления не использовать ошибку wrapper как доказательство отсутствия сессии.

## 2026-11-20 — автономные Rust-фикстуры ChatGPT и Z.ai теряют контекст crate

На ревизии `ec29cc62` команды `cargo check --manifest-path acceptance/native/chatgpt/Cargo.toml` и `cargo check --manifest-path acceptance/native/z-ai/Cargo.toml` завершаются с `too many leading super keywords`. Оба манифеста используют модуль адаптера как корень отдельной библиотеки, хотя модуль импортирует `super::cdp` и зависимости основного crate. Сбой воспроизведён на исходной ревизии при проверке браузерных адаптеров. Их модульные тесты доступны через `cargo test --manifest-path crates/herder/Cargo.toml --lib`.

## 2026-11-20 — периодический отказ запуска фикстуры Codex при параллельных тестах

При запуске `cargo test --locked --offline --manifest-path crates/herder/Cargo.toml -j 5` на Linux тест `adapters::codex::create::tests::invalid_key_is_definitely_not_sent_by_both_ports` однажды завершился с `ExecutableFileBusy (ETXTBSY)`. Сбой возник в `fake_create_control` в `crates/herder/src/adapters/codex/create.rs` при запуске только что записанного `fake-codex`, до проверки пустого ключа. На том же рабочем дереве тест проходил и раньше. Детерминированного воспроизведения пока нет.

## 2026-11-20 — Git не читает историю по всем ссылкам в checkout Agent Herder

При проверке браузерных адаптеров команда `git log --all -1 --oneline` дважды завершилась с `fatal: bad object refs/codex/turn-diffs/captures/1795141019370/51b4951b-d158-446b-b18d-24ed902d0229/base`. В том же рабочем дереве команда `git log -1 --oneline HEAD` прочитала текущий коммит.

## 2026-11-20 — незавершённая подготовка слота Broker удерживает окно выпуска

- После ошибки `pip check` в защищённом выпуске Account Broker контроллер оставил `occupancyState=unknown` и `reconcileRequired=true`. Кандидат green не запускался. Журнал переключения подтверждает, что текущий blue обслуживает запросы в состоянии `committed`.
- Это воспроизводится при ошибке подготовки до `switch` внутри `BrokerReleaseGuard`. После завершения процесса попытки закрыть ту же аренду контроллер отклоняет, пока нет подтверждения результата.
- После истечения аренды при свободной блокировке цели установленный Herder показал `stale_unknown`. Обычный `acquire` перенёс прежнюю запись в карантин и выдал новую аренду для выпуска Broker. Проверки перед продолжением описаны в [жизненном цикле выпуска](docs/canonical-release-cutover.md#effect-lifetime).

## 2026-11-20 — плавающий отказ CI на чтении квоты перед мутацией в fleet owner transport

- **Симптом:** в CI-шаге `Verify peer transport, owner authentication, and process generation` тест `tests/harness-mesh-fleet-owner-http-transport.test.ts` → `sends one create with exact digest and does not replay a lost response` иногда завершается с `expected 'fleet_node_info' to be 'model_quotas'`.
- **Расположение:** `tests/harness-mesh-fleet-owner-http-transport.test.ts:146`. Тест ждёт, пока защита прочитает квоту получателя (`model_quotas`), но успевает прочитать предыдущий вызов (`fleet_node_info`).
- **Воспроизведение:** детерминированного воспроизведения нет. На ревизии `d25dcbed` (`origin/main`) файл теста и его зависимости не менялись: десять последовательных локальных прогонов этого файла прошли. В CI тот же коммит прошёл routing при повторном запуске.
- **Контекст:** поверхность TypeScript (`src/**`, `tests/**`) в ветке `codex/rust-chatgpt-zai-adapters` побайтово совпадает с `origin/main`, поэтому дефект не связан с Rust-адаптерами ChatGPT и Z.ai. Ошибка указывает на гонку порядка вызовов в самом тесте, а не на изменение поведения транспорта.


## 2026-11-20 — CI-шаг маршрутизации флота изредка падает без связи с изменением

- **Симптом:** в CI-шаге `Verify peer transport, owner authentication, and process generation` тест `tests/harness-mesh-fleet-owner-http-transport.test.ts` → «sends one create with exact digest and does not replay a lost response» падает с `expected 'fleet_node_info' to be 'model_quotas'`. Guard читает квоту получателя перед мутацией, но тест успевает прочитать последний вызов раньше, чем появится чтение квоты.
- **Воспроизведение:** нагрузка на раннере тестовом шаге; локальный прогон того же файла 10 раз подряд проходит.
- **Контекст:** этот шаг падал и на `main` (`d25dcbed`), то есть до текущей работы. Ветка `codex/rust-chatgpt-zai-adapters` не меняет ни одного файла TypeScript в `src/**` и `tests/**` относительно `origin/main`, поэтому её код не может быть причиной. Повторный прогон того же коммита в CI проходит. Считать единичный отказ этого шага флейком и не повторять тест ради «красного» статуса.


## 2026-11-28 — Rust-тест каталога расходится со списком действий sessions

В базовой версии ветки hx/claude тест в crates/herder/src/mcp/catalog.rs перечисляет для sessions только list, а схема также публикует inventory. Воспроизведение из корня проекта — `cargo test --manifest-path crates/herder/Cargo.toml --lib discovery_and_dispatch_agree_on_all_action_branches`. Проверка падает на сравнении множеств действий. Обнаружено при проверке адаптера Claude.

## 2026-12-01 — сбой теста повторного create_with_prompt

При проверке архивации прогон `cargo test --locked -j1 --manifest-path crates/herder/Cargo.toml --test scoped_stop_gate` дал отказ `create_prompt_success_and_unknown_create_are_never_replayed` на проверке `creator.calls`, получено 1 вместо 0. Расположение — `crates/herder/tests/scoped_stop_gate.rs:2894`. Остальные 43 теста прошли, один пропущен. Базовая версия отдельно не проверялась. Журнал находится в `/home/roomhacker/herder-artifacts/hx-session-archive/targeted.log`.

## 2026-12-05 — второй инстанс хердера с тем же instance_ref забирает чужой спул завершений

- **Симптом.** Изолированный dev-инстанс `herder-http` с `instance=codex-local` и общим с боевым HOME каждые 2 секунды читает `~/.local/state/agent-herder/cloud-completion-spool`; при совпадении `instance_ref` он регистрирует запись в своей базе и удаляет файл — рабочий хердер эту запись уже не увидит.
- **Расположение.** `crates/herder/src/bin/herder_native_stdio/owner_callbacks.rs:507-511` (каталог спула берётся только из `$HOME`, переключателя нет), `:586-594` (владелец выбирается только по `instance_ref`), `:613-614` (удаление файла после регистрации).
- **Воспроизведение.** Положить валидную запись в спул, поднять второй инстанс с тем же HOME и `instance=codex-local`: запись исчезнет из спула и появится в `settings` области `cloud-completion` его базы.
- **Контекст.** Найдено при сборке dev-инстанса для диагностики колбэков «родитель» (05.12.2026). В бою не наблюдалось: спул пуст на 22:47. Обход для стендов — запуск с чужим HOME (`env -i HOME=<свой каталог>`); рецепт передан лиду. Не исправлялось: вне задания.

## 2026-12-05 — поток, чей app-server умер, навсегда остаётся «running» (stdio-режим codex-привязки)

- **Симптом.** В изолированном dev-инстансе (свой CODEX_HOME, без `AHAP_CODEX_SOCKET`) ход ребёнка начался (`task_started`), инстанс остановили через секунду — `codex app-server --stdio` умер вместе с ним. Дальше `session status` всегда `running`, `deliver` отклоняет с `delivery_refused`, `stop` отвечает `{"hold":"active","native_interrupt":"not_sent"}` и ничего не обрывает.
- **Расположение.** `crates/herder/src/adapters/codex/connection.rs:255-262` (stdio-ребёнок без отдельного процесса-хозяина хода), `crates/herder/src/bin/herder_native_stdio/native_reader.rs:96-131` (активный ход без признака жизни процесса считается `Busy`).
- **Воспроизведение.** Поднять изолированный инстанс по рецепту `/tmp/opencode/herder-parent/RECIPE.md`, сделать `create`, сразу `kill -INT` инстанса, поднять снова: поток `01a247de-8753-70e3-be44-2876b22ef870` в `/tmp/opencode/herder-parent/codex-home/sessions` показывает картину выше.
- **Контекст.** Найдено при проверке изолированного рецепта для контура A «родитель» (05.12.2026, 23:21–23:35). Боевой хердер работает через daemon-сокет, там хозяин хода живёт отдельно. Не исправлялось: вне задания; для стендов правило — не останавливать инстанс, пока идёт ход.
