# Обнаруженные дефекты

## 2026-12-06 — `cargo test` крейта herder ничего не запускает: один тестовый файл не компилируется

- **Симптом.** `cargo test --manifest-path crates/herder/Cargo.toml` на main (a3f0efc1) обрывается на компиляции: `error[E0432]: unresolved import herder::adapters::zcode::app_server` в `tests/zcode_app_server_protocol.rs`; `--no-fail-fast` не помогает.
- **Воспроизведение.** Команда выше в чистом дереве a3f0efc1. Обход — перечислить цели: `cargo test --lib --test <имя>…` без этого файла.
- **Контекст.** Найдено на гейте стадии 4.1 контура «допуск». На этой машине до правки (a3f0efc1) падают ещё 29 тестов herder, у herder-http `launcher`, `panel_chats`, `settings_owner` («untrusted scoped gate» в фикстуре); `herder-compat` не собирается («failed to get futures-util»); `cargo clippy --all-targets -- -D warnings` даёт 140 ошибок.

## 2026-12-06 — `configure set_session` с корректной моделью отвечает `settings_update_unconfirmed`

- **Симптом.** На codex 0.170.0 `configure{action:set_session, settings:{model:<модель из каталога>}}` ждёт 20 с и возвращает `settings_update_unconfirmed` / `effect:unknown`; модель вне каталога даёт `unsupported_model`.
- **Воспроизведение.** Dev-инстанс с настоящим codex: боевой бинарарий 6d6386d5 и сборка стадии 4.1 ведут себя одинаково (подтверждение `thread/settings/updated` не приходит).
- **Контекст.** Найдено при проверке того, что общий цикл `model/list` (`settings.rs`) не меняет поведение `configure`.

## 2026-12-05 — сканер колбэков монополизирует общий читатель Codex (причина «No current model catalog available»)

- **Симптом.** `discover models(instance_ref=codex-local)` и `sessions inventory` (секция `runtime`) в бою отвечают «No current model catalog available» / `complete:false` за 13–27 мс, хотя `model/list` с нового соединения отдаёт 511 моделей за 6 страниц (~120 мс).
- **Воспроизведение.** Пять свежих наблюдений `discover models` с 22:37 по 23:30 МСК 05.12.2026 — все отрицательные; `sessions inventory` 0/9 захватов мьютекса.
- **Причина.** `owner_models.rs:46` и `owner_codex_inventory.rs:66` берут общий `Arc<Mutex<CodexReader>>` через `try_lock`, а его почти непрерывно держит `owner_callbacks.rs:629-668` → `owner_callback_turns.rs:49-55` → `read.rs:275-301` (`thread/read` с `includeTurns=true` по 144 отслеживаемым детям с 1.9 ГБ rollout каждые 2 с). Отрицательный результат кэшируется на 60 с (`application/models.rs:460-470`).

## 2026-12-05 — авто-продолжение пишет по строке `rejected` каждые 30 с на каждый стоящий поток

- **Симптом.** В боевой `state.db` сотни строк `intents` с одним и тем же `intent_id` (`codex-recovery-intent:…`, state `rejected`) на одну сессию за ~6 часов.
- **Воспроизведение.** `select state,count(*) from intents where request_key like 'codex-recovery:%' group by state` по `/home/roomhacker/herder-artifacts/installed-v1/herder-owner-home/authority/state.db` (только чтение).
- **Контекст.** Обнаружено при диагностике контура «допуск»; лечится удержанием (Hold) вместо попытки, когда слот модели занят.

## 2026-12-05 — create, у которого умер первый ход, не подтверждается и не авто-продолжается

- **Симптом.** Если первый ход созданной сессии падает (429/401), `mcp-create-intent` остаётся `admitted`, задача `create-operation` — `working`, сессия не получает гранты восстановления. В бою `create-v1`: 36 `admitted`, 0 `confirmed`.
- **Воспроизведение.** Dev-инстанс: `create` → ход падает → `codex-recovery-intent` не появляется; задача становится `completed` только после `tasks/get` от клиента с расширением `io.modelcontextprotocol/tasks`.
- **Контекст.** Контур A (квитанции create). `registration.rs:280` требует `state='confirmed'` для членства.

## 2026-12-05 — `current_settings` повторно цепляет control-соединение к простаивающим потокам

- **Симптом.** Чтение `session status`/`export` через `settings.rs:37-75` делает `thread/resume` ради service tier: хердер снова подписывается на поток, и daemon держит writer-lock до перезапуска хердера.
- **Контекст.** Обнаружено при диагностике writer-lock (контур «допуск», шаг 2 меняет на чтение без подписки).

## 2026-12-05 — SessionRecovery::tick глотает причину отказа

- **Симптом.** `session_recovery.rs:885` возвращает `unwrap_or(false)`: когда восстановление не доходит до запуска, в журнале ничего нет; причину (гранты, граница, маршрут, история попыток) можно найти только отладчиком.
- **Контекст.** На dev-инстансе авто-продолжение не сработало за отведённое время; причина не локализована.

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
- **2026-12-06 — model admission не видит codex-процессы вне app-server.**
  - **Симптом.** Учёт занятости для `model-admission.json` читает только `thread/loaded/list` и `thread/read` выбранного демона Codex. Отдельные TUI, `codex exec` и другие процессы, которые не представлены этим демоном, в `active` не попадут.
  - **Воспроизведение.** Запустить отдельный Codex-процесс с тем же provider/model вне выбранного app-server, затем выполнить create через herder. В снимке допуска будет только поток, видимый через RPC выбранного демона.
  - **Контекст.** Это ограничение источника наблюдаемости стадии 4.2. Лимит и очередь остаются корректными для потоков, которые видит демон. Расширение учёта до внешних процессов относится к отдельной задаче.
# Обнаруженные дефекты

## 2026-12-06 — десять lib-тестов красные на исходном main вне изменений контура «чтение»

- **Симптом.** `cargo test --locked --manifest-path crates/herder/Cargo.toml --lib -- application::` на `a3f0efc1` падает в `lease_queue::tests::concurrent_writers_observe_a_single_holder` (`lease_queue.rs:486`) и во всех 9 тестах `project_release_bridge::reconcile::repair::tests` (`tests.rs:172`, `left: Null, right: 122`).
- **Воспроизведение.** Чистый `git archive a3f0efc1` в отдельный каталог, обе команды выше: 0 passed / 1 failed и 0 passed / 9 failed без единой правки.
- **Контекст.** Найдено при прогоне соседних тестов квот. К файлам `lease_queue.rs` и `project_release_bridge/` контур не прикасался. Похоже на зависимость от локальной среды (repair-тесты ждут запись 122 в journal). Чинить отдельно.

## 2026-12-05 — create не сохраняет отправителя: у сессий нет родителя

- **Симптом.** В боевом `state.db` у всех 451 привязки `lineage.sender_ref` и `lineage.parent_ref` пусты; в `settings` 27 записей `created_by`, и ни в одной не заполнены `created_by_session`/`parent_session`. `sessions list` и `watch scope=mine` поэтому не могут показать родителя созданной хердером сессии.
- **Воспроизведение.** Копия боевого `state.db` (только чтение): `select count(*) from settings where setting_key='created_by' and value_json like '%"created_by_session":{%'` → 0.
- **Причина.** `crates/herder/src/application/scoped_stop/create_prompt.rs:267` берёт `authority.caller_session()`, а на ingress ведущих self-binding пуст (`owner_launch.rs:1222-1227`), поэтому `record_attribution(…, None, …)` пишет null. Явный `sender` из `create` в атрибуцию не попадает.
- **Контекст.** Найдено в контуре «чтение» (список сессий). Это мутация на пути `create`, вне контура; исправление — одна строка в `create_prompt.rs` (брать `sender` из запроса, когда `caller_session` пуст).

## 2026-12-05 — clippy -D warnings и cargo fmt красные на исходном main

- **Симптом.** `cargo clippy --locked --manifest-path crates/herder/Cargo.toml --lib -- -D warnings` на `a3f0efc1` останавливается на 125 ошибках в 60+ файлах (`scoped_stop.rs`, `create_task.rs`, `ahap.rs`, `remote_controller.rs`…). `cargo fmt --check` переписывает 6 файлов без моих правок.
- **Воспроизведение.** Обе команды на чистом `a3f0efc1`; в `.github/workflows/fleet-session.yml` шага clippy/fmt нет — гейт только `cargo build --locked`.
- **Контекст.** Clippy 1.96 строже той версии, на которой писался код. Правки контура «чтение» не добавили ни одного замечания (проверено: 0 попаданий на добавленных строках). Чинить массово — отдельная задача, не смешивать с функциональными правками.

## 2026-12-06 — `cargo test` крейта herder ничего не запускает: один тестовый файл не компилируется

- **Симптом.** `cargo test --manifest-path crates/herder/Cargo.toml` на main (a3f0efc1) обрывается на компиляции: `error[E0432]: unresolved import herder::adapters::zcode::app_server` в `tests/zcode_app_server_protocol.rs`; `--no-fail-fast` не помогает.
- **Воспроизведение.** Команда выше в чистом дереве a3f0efc1. Обход — перечислить цели: `cargo test --lib --test <имя>…` без этого файла.
- **Контекст.** Найдено на гейте стадии 4.1 контура «допуск». На этой машине до правки (a3f0efc1) падают ещё 29 тестов herder, у herder-http `launcher`, `panel_chats`, `settings_owner` («untrusted scoped gate» в фикстуре); `herder-compat` не собирается («failed to get futures-util»); `cargo clippy --all-targets -- -D warnings` даёт 140 ошибок.

## 2026-12-06 — `configure set_session` с корректной моделью отвечает `settings_update_unconfirmed`

- **Симптом.** На codex 0.170.0 `configure{action:set_session, settings:{model:<модель из каталога>}}` ждёт 20 с и возвращает `settings_update_unconfirmed` / `effect:unknown`; модель вне каталога даёт `unsupported_model`.
- **Воспроизведение.** Dev-инстанс с настоящим codex: боевой бинарарий 6d6386d5 и сборка стадии 4.1 ведут себя одинаково (подтверждение `thread/settings/updated` не приходит).
- **Контекст.** Найдено при проверке того, что общий цикл `model/list` (`settings.rs`) не меняет поведение `configure`.

## 2026-12-05 — сканер колбэков монополизирует общий читатель Codex (причина «No current model catalog available»)

- **Симптом.** `discover models(instance_ref=codex-local)` и `sessions inventory` (секция `runtime`) в бою отвечают «No current model catalog available» / `complete:false` за 13–27 мс, хотя `model/list` с нового соединения отдаёт 511 моделей за 6 страниц (~120 мс).
- **Воспроизведение.** Пять свежих наблюдений `discover models` с 22:37 по 23:30 МСК 05.12.2026 — все отрицательные; `sessions inventory` 0/9 захватов мьютекса.
- **Причина.** `owner_models.rs:46` и `owner_codex_inventory.rs:66` берут общий `Arc<Mutex<CodexReader>>` через `try_lock`, а его почти непрерывно держит `owner_callbacks.rs:629-668` → `owner_callback_turns.rs:49-55` → `read.rs:275-301` (`thread/read` с `includeTurns=true` по 144 отслеживаемым детям с 1.9 ГБ rollout каждые 2 с). Отрицательный результат кэшируется на 60 с (`application/models.rs:460-470`).

## 2026-12-05 — авто-продолжение пишет по строке `rejected` каждые 30 с на каждый стоящий поток

- **Симптом.** В боевой `state.db` сотни строк `intents` с одним и тем же `intent_id` (`codex-recovery-intent:…`, state `rejected`) на одну сессию за ~6 часов.
- **Воспроизведение.** `select state,count(*) from intents where request_key like 'codex-recovery:%' group by state` по `/home/roomhacker/herder-artifacts/installed-v1/herder-owner-home/authority/state.db` (только чтение).
- **Контекст.** Обнаружено при диагностике контура «допуск»; лечится удержанием (Hold) вместо попытки, когда слот модели занят.

## 2026-12-05 — create, у которого умер первый ход, не подтверждается и не авто-продолжается

- **Симптом.** Если первый ход созданной сессии падает (429/401), `mcp-create-intent` остаётся `admitted`, задача `create-operation` — `working`, сессия не получает гранты восстановления. В бою `create-v1`: 36 `admitted`, 0 `confirmed`.
- **Воспроизведение.** Dev-инстанс: `create` → ход падает → `codex-recovery-intent` не появляется; задача становится `completed` только после `tasks/get` от клиента с расширением `io.modelcontextprotocol/tasks`.
- **Контекст.** Контур A (квитанции create). `registration.rs:280` требует `state='confirmed'` для членства.

## 2026-12-05 — `current_settings` повторно цепляет control-соединение к простаивающим потокам

- **Симптом.** Чтение `session status`/`export` через `settings.rs:37-75` делает `thread/resume` ради service tier: хердер снова подписывается на поток, и daemon держит writer-lock до перезапуска хердера.
- **Контекст.** Обнаружено при диагностике writer-lock (контур «допуск», шаг 2 меняет на чтение без подписки).

## 2026-12-05 — SessionRecovery::tick глотает причину отказа

- **Симптом.** `session_recovery.rs:885` возвращает `unwrap_or(false)`: когда восстановление не доходит до запуска, в журнале ничего нет; причину (гранты, граница, маршрут, история попыток) можно найти только отладчиком.
- **Контекст.** На dev-инстансе авто-продолжение не сработало за отведённое время; причина не локализована.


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
## 2026-12-05 — публичный вход MCP `agent.bezrabotnyi.com/mcp` отвечает без проверки подлинности

- **Симптом.** После перехода порта 18787 на Rust-хердер (первый ответ Rust в журнале nginx — 05.12.2026 15:06:14 МСК) запрос к публичному MCP-входу доходит до обработчиков без токена. `GET https://agent.bezrabotnyi.com/mcp` без `Authorization` отвечает `405 Method Not Allowed` (18 байт) от транспортного слоя MCP, а не `401` с `WWW-Authenticate`. На изолированном dev-инстансе a3f0efc1 `POST /mcp` `tools/list` без токена и без метаданных попадает в обработчик и получает `-32602 request metadata requires protocolVersion and clientCapabilities`, то есть шлюза нет. OpenCode 2.4.3 подключается с 38 инструментами, не посылая ни `Authorization`, ни Cookie.
- **Расположение.** `crates/herder-http/src/main.rs:55-59` (нет `--auth-config` → `access::Config::None`), `crates/herder-http/src/access.rs:45` (шлюз `None` для loopback), `deploy/fleet/rollout-rust-http.py:70-81,119-121` (генерирует юнит без `--auth-config`; комментарий «This generated unit has no --auth-config»). nginx `sites-available/agent.bezrabotnyi.com`, `location = /mcp`: `auth_request off`, `Authorization` пробрасывается, но Rust его не читает.
- **Воспроизведение.** Только чтение: `curl -s -o /dev/null -w '%{http_code}\n' https://agent.bezrabotnyi.com/mcp` даёт `405`; шлюз давал бы `401`. На dev-инстансе — проверки R4 и R5 скрипта `/tmp/opencode/herder-door/scratch/door_probe.py`.
- **Контекст.** Найдено при диагностике контура «входная дверь MCP». До перехода тот же путь давал `401` (сервер TypeScript: статический bearer, выданный клиентский токен или OAuth). Исправление `initialize` (−32022) само по себе открывает эту дверь любому стандартному клиенту, поэтому выкладывать его нужно вместе с замком. Не устранял.

## 2026-12-06 — встроенный OAuth-замок `main` 27467ebf: найдено на изолированном dev-инстансе

- **Challenge ведёт не туда.** `crates/herder-http/src/access.rs`, ветка `Config::OAuth`: `WWW-Authenticate` содержит `resource_metadata="https://agent.bezrabotnyi.com/mcp/.well-known/oauth-protected-resource/mcp"` — `/mcp` приклеен дважды, потому что суффикс `/.well-known/…` добавляется к `resource`, который уже кончается на `/mcp`. Клиент, следующий RFC 9728, получает вместо метаданных страницу входа SSO (через nginx) или 401 (напрямую). Воспроизведение: dev-инстанс с `--public-origin https://agent.bezrabotnyi.com`, `POST /mcp` `initialize` без токена. Из-за этого же проверка готовности выкладки, которая с этого шага ждёт точный URL, остаётся ложной.
- **Замок закрывает веб-кабинет.** Шлюз `Gate::Opaque` вешается на все защищённые маршруты, а не только на `/mcp`: `GET /api/models`, `/api/events`, `/api/fleet/hosts` без OAuth-токена отвечают 401. Браузерного токена у кабинета нет.
- **Регистрация только для ChatGPT.** `crates/herder-http/src/oauth.rs`, `register_client` принимает один redirect `https://chatgpt.com/connector_platform_oauth_redirect`; loopback-redirect Codex, OpenCode и Claude получают 400 `invalid_client_metadata`.
- **Согласие принимает любого пользователя SSO.** `begin` и `approve` требуют только 204 от `http://127.0.0.1:18991/check`. TypeScript сверял `X-GPTAdmin-User` с именем владельца и Origin для POST (`src/web/fleet-wiring.ts:203-205,267-268`). При нескольких учётных записях SSO любая из них выдаст себе токен со scope владельца.
- **Срок кода не проверяется, хранилище не чистится.** В `exchange` нет проверки `expires_at` у кода (заявленные 120 секунд не действуют); просроченные `transactions` и `codes` не удаляются, файл состояния растёт.
- Не устранял: замок делает хозяин. Доказательства: `/tmp/opencode/herder-door/evidence/step2-oauth-locked-dev-probe.log`.
## 2026-12-05 — workflow: тик может запустить второй advance того же запуска

- **Симптом.** После `sleep`, timer-`wait` или ответа агента тик каждую секунду порождает новый `advance`, пока предыдущий не записал состояние: немедленные эффекты (`mcp`, `deliver`, `callback`) выполняются повторно.
- **Расположение.** `crates/herder/src/workflows.rs:700-837` (тик берёт задания в `waiting`, не переводя их в `running`), `crates/herder/src/workflows.rs:839-977` (`advance` не меняет состояние до завершения).
- **Воспроизведение.** Установлено по исходникам, на a3f0efc1 не воспроизводилось: нужен немедленный эффект длительнее секунды (`await sleep(1500); await mcp(...)`, где вызов `mcp` идёт дольше секунды) — тот же инструмент вызывается повторно каждый тик.
- **Контекст.** `deliver` защищён ключом `workflow:<key>`, `mcp` — нет. Найдено при карте движка workflow.

## 2026-12-05 — workflow mcp(): цель и инструмент берутся из source без ограничения

- **Симптом.** Комментарий `crates/herder/src/application/fleet/relay.rs:156` говорит, что target взят из защищённого биндинга, но `crates/herder/src/workflows.rs:984-999` передаёт в relay любые `target` и `tool` из source пользователя; исполнение идёт под биндингом gptadmin владельца.
- **Воспроизведение.** `workflow save` с `mcp("shell:<host>", "shell_exec", {...})` (так написан `lead-branch-debt` в state боевого `codex-local`), затем `workflow run`.
- **Контекст.** Права не шире прав самого владельца в gptadmin, но «только чтение» не гарантировано ничем. Найдено при карте движка workflow.

## 2026-12-05 — herder-http: /hooks/{source} смонтирован вне защиты

- **Симптом.** Webhook для любого источника, кроме github, принимается без подписи, вне `protect()` и вне проверки Host/Origin.
- **Расположение.** `crates/herder-http/src/main.rs:213-217`, `crates/herder-http/src/hooks.rs:32-36`.
- **Воспроизведение.** На dev-инстансе a3f0efc1 без `--auth-config`: `POST http://127.0.0.1:<порт>/hooks/test` с JSON-телом и без заголовков даёт `202 accepted` и запускает workflow с триггером `webhook.source = "test"`. На бою не проверялось (только чтение).
- **Контекст.** Снаружи путь закрыт cookie-auth nginx (`/etc/nginx/sites-available/agent.bezrabotnyi.com`, `location /`); на loopback доступен любому локальному процессу. Найдено при карте движка workflow.

## 2026-12-05 — workflow: нет лимита времени на компиляцию и выполнение скрипта

- **Симптом.** Компиляция запускает `node` без таймаута, а выполнение скрипта не ограничено по времени и памяти: бесконечный цикл в `main` навсегда вешает запуск и занимает поток исполнителя.
- **Расположение.** `crates/herder/src/workflows.rs:450-457` (`Command::output()` без таймаута), `crates/herder/src/workflows.rs:1482-1537` (только стек 256 КиБ, лимита памяти и прерывания нет).
- **Воспроизведение.** Сохранить workflow с бесконечным циклом в `main` и запустить: запуск не приходит ни в одно из состояний, которые берёт тик, и остаётся висеть.
- **Контекст.** Найдено при карте движка workflow; не исправлялось, справочник API предупреждает об отсутствии лимита.

## 2026-12-05 — cargo test крейта herder не собирается и мешает соседям на общем хосте

- **Симптом.** `cargo test --manifest-path crates/herder/Cargo.toml` падает на сборке тест-таргета `zcode_app_server_protocol`: `unresolved import herder::adapters::zcode::app_server`. Кроме того, тесты `project_release_bridge::reconcile::repair` берут настоящую аренду `repair-deployment` в `~/.herder/leases` от имени `fixture-session`: параллельные прогоны разных исполнителей мешают друг другу, а фиктивная аренда на 5 минут остаётся в рабочем каталоге.
- **Расположение.** `crates/herder/tests/zcode_app_server_protocol.rs:1`; `crates/herder/src/application/project_release_bridge/reconcile/repair/tests.rs:101` (каталог аренд берётся из `HERDER_LEASE_DIR`, `application/lease_queue.rs:192`, тестами не переопределяется).
- **Воспроизведение.** На a3f0efc1 без изменений: указанный `cargo test` даёт `error[E0432]`; `cargo test --lib` даёт 10 падений `project_release_bridge::reconcile::repair::tests::*` (9) и `lease_queue::tests::concurrent_writers_observe_a_single_holder` (1) — те же десять падают в чистом экспорте коммита с изолированным `HERDER_LEASE_DIR`; `adapters::ahap::tests::timeout_never_replays_a_possibly_sent_mutation` падает только под полной параллельной нагрузкой и проходит отдельно.
- **Контекст.** Найдено при гейте стадии 1 workflow; причины десяти падений не разбирались. Для прогона остального: `HERDER_LEASE_DIR=<своя папка>` и исключение несобирающегося таргета.

## 2026-12-06 — `tests/list_application.rs` не компилируется после добавления поля `parent`; тест восстановления codex-потока флапирует

- **Симптом.** `cargo test --manifest-path crates/herder/Cargo.toml --test list_application` падает на компиляции: `error[E0063]: missing field parent in initializer of herder::mcp::catalog::Sessions` (`tests/list_application.rs:245`). Кроме того, `launcher_scoped_profile::native_codex_owner_recovers_the_same_thread_once_after_restart` падает в 2 прогонах из 6 с разными сообщениями (`expected 4 durable admissions, saw 3` в `:1595`; расхождение ответа в `:1330`).
- **Расположение.** `crates/herder/tests/list_application.rs:245` (второй и третий инициализаторы `Sessions::List` получили `parent`, этот — нет); `crates/herder/tests/launcher_scoped_profile.rs:1330,1595`.
- **Воспроизведение.** На чистом экспорте `main` 0c983537: первая команда даёт указанную ошибку; второй тест на чистом `main` — pass 4 / fail 2 из 6 прогонов по одному (свежий `HERDER_LEASE_DIR` на каждый прогон), на ветке с правками движка workflow — те же 4 / 2.
- **Контекст.** Найдено на гейте стадий 2–3 контура «workflow» после слияния `main`. Поле `parent` добавлено коммитом 32ca3167 (контур «чтение»). Не устранял: правка тестов других контуров вне задания.

## 2026-12-06 — deliver в сессию, созданную через create, отказан без причины

- **Симптом.** `deliver {action:"session"}` в codex-сессию, созданную `create` с `on_complete: notify_parent`, отвечает `delivery_refused` (effect none): в работающую — в режимах `current` и `queue` (05:24–05:26), в освободившуюся — в режиме `start` (05:40); у ведущего Раст-волны тот же отказ назван `session_unavailable`. В журнале `agent-herder.service` записей нет: причина проглатывается.
- **Расположение.** Бой `76a558c0`; путь отказа MCP `deliver` для codex-local; квитанция `deliver {action:"receipt"}` показывает `complete: true, found: false, automatic_continuation: true`.
- **Воспроизведение.** Создать сессию (`instance_ref codex-local`), затем послать в неё сообщение тем же отправителем — отказ во всех трёх режимах.
- **Контекст.** Найдено при попытке передать уточнение работающему исполнителю (ветка `fix/herder-ask-20261206`). Ветка `fix/herder-deliver-20261206` (425164bd) ждёт вливания; покрывает ли она этот случай, не проверено.

## 2026-12-06 — create отвечает outcome_unknown, хотя сессия создана

- **Симптом.** `create {action:"create"}` дважды (05:19:58 и 05:40:09) ответил `{"code":"outcome_unknown","effect":"unknown","retry":"forbidden","message":"durable mutation was admitted but its native receipt is not yet confirmed"}` с `task_ref create-operation:…`; оба раза сессия была создана и работала (rollout `…01a24926-a281…`, `…01a24939-1b9b…`), колбэк `notify_parent` дошёл. Первый раз совпал с перезапуском боя в 05:20:42, второй — с нагрузкой хоста 71; в 05:19 перед этим create ответил `model_catalog_unavailable`.
- **Воспроизведение.** Создать сессию под нагрузкой (параллельные cargo-сборки) — ответ `outcome_unknown`; сессия находится по фразе промпта в `~/.codex/sessions/<дата>/rollout-*.jsonl`.
- **Контекст.** Инструмента чтения `create-operation` в MCP нет (`job_get` отвечает `job: null`). Найдено при запуске исполнителей движка workflow.

## 2026-12-06 — фикстура repair-тестов пишет псевдоскрипт в JSON-кавычках

- **Симптом.** В фикстуре `project_release_bridge/reconcile/repair/tests.rs` файл `sealed-bridge` пишется через `private(&executable, &json!("#!/bin/sh\n"))`: в файле оказывается JSON-строка `"#!/bin/sh\n"` в кавычках, это не валидный shebang; `execve` такого файла вернёт ENOEXEC.
- **Расположение.** `crates/herder/src/application/project_release_bridge/reconcile/repair/tests.rs:92` (коммит fa7d88ef).
- **Воспроизведение.** Прочитать содержимое `sealed-bridge` после сборки фикстуры.
- **Контекст.** Для семи guard-тестов безвредно: они не ждут успешного исполнения. Если фикстуру понадобится исполнять — писать байты напрямую (`fs::write(&executable, b"#!/bin/sh\n")`) с теми же правами.

## 2026-12-06 — wait вида `workflow_run` никогда не срабатывает: реестр запусков не подключён к wait-контуру

- **Симптом.** Правило `wait { kind: "workflow_run", run_id }` принимается (`armed`), но остаётся `armed` без `detail` неограниченно долго — и на запуске, который уже `failed`, и на запуске, который завершился `completed` при живом правиле. Сессию никто не будит, причина до неё не доходит.
- **Расположение.** `crates/herder/src/application/scoped_stop/wait_automation.rs:269-280` (`job_registry` требует `workflow_jobs`, иначе `workflow_runtime_unavailable`); `:255-263` (`with_workflow_jobs`); `:1033` (`external_condition(...)?`); `:1272` (`let _ = self.reconcile_rule(...)` глотает ошибку). Сеттер `with_workflow_jobs(` не вызывается ни в одном месте дерева (на `main` 71517073 и на 36c4d1b5 — 0 вызовов) с коммита 02c1f93f.
- **Воспроизведение.** Изолированный dev-инстанс из 36c4d1b5 (port 18958, свой `CODEX_HOME` и `HERDER_LEASE_DIR`, профиль без recovery/autopilot): сохранить workflow с отказом create (`ask` на модели не из каталога) → запуск `failed` за 5 с; `wait {kind:"workflow_run"}` на него → `armed` спустя 110 с. Контроль: тот же wait, зарегистрированный на работающий запуск с `sleep(8000)` → запуск `completed`, правило всё равно `armed` спустя 50 с.
- **Контекст.** Найдено при живой проверке кандидата 36c4d1b5 (контур «ask», п.4 — срабатывание wait на failed-запуске). Дефект `main`, не кандидата. Не устранял.

## 2026-12-06 — `automation get` изредка отвечает `scope_unavailable` во время записи тика

- **Симптом.** Разовое чтение `automation get` вернуло `scope_unavailable` в момент, когда тик контура ожиданий писал состояние; повторное чтение списка правил — полное, без ошибки.
- **Контекст.** Наблюдение из третьей живой проверки ожиданий запусков (дев-инстанс из `676dd54e`, 07:07–07:10), на результат не повлияло. Похоже на отказ читателя при занятом писателе — тот же класс, что был у каталога моделей. Не воспроизводилось специально.

## 2026-12-06 — deliver в codex-сессию, созданную create, отказан во всех режимах: `activity_unknown`

- **Симптом.** `deliver {action:"session"}` в codex-сессию отвечает `delivery_refused` (effect none) во всех трёх режимах: `start` после конца хода, `current` и `queue` в занятую цель; с `6e82182f` отказ называет причину — `activity_unknown`. Квитанция `complete: true, found: false`; строки доставки в `state.db` нет — отказ до durable-записи.
- **Расположение.** `owner_launch.rs` `OwnerNativeReader::snapshot` → `native_reader.rs` `snapshot_from_metadata` ставит activity = Idle только для статуса потока `idle`, иначе Unknown → `target.rs` `deliver_scoped` → `decide_send` → `Decision(ActivityUnknown)`. Читатель рекламирует только `deliver.start`; `current` и `queue` согласовываются в `start` (`negotiate_delivery_mode`). Отдельный `codex app-server` на том же `CODEX_HOME` после упавшего хода показывает статус `idle`, а чтение самого хердера — нет.
- **Воспроизведение.** Изолированный dev-инстанс: create → deliver в трёх режимах; таблица — `/tmp/opencode/herder-workflow/ab-dev-check/RESULT.md` (на server-100).
- **Контекст.** Ветка `fix/herder-deliver-20261206` (425164bd, `with_delivery_mode`) этот путь не задевает — живая проверка 08:06–08:11 это показала; не влита. Нужны определение активности по живому состоянию потока и очередь доставки на стороне хердера для codex.

## 2026-12-06 — очередь по лимиту модели: второй create не отвечает `state: queued`, лимит применяется только после рестарта

- **Симптом.** Ветка `fix/herder-admission-20261205` (0b6c4ff9): при лимите terra `maxConcurrent=1` два create подряд — ходы не перекрываются (второй начинается через 24–38 мс после конца первого), но второй create блокируется на 13,7–19,4 с до слота и отвечает `outcome_unknown`, а не `state: queued, position 1`. Лимит, записанный через `PUT /api/settings` в работающий инстанс, не действует — только после рестарта.
- **Расположение.** Ожидание — `admit_submission` в `adapters/codex/control.rs` до `turn/start`; входная проверка `check_admission` в `mcp_create.rs` пропускает второй create (причина не установлена: снимок входа видит 0 активных ходов в stdio-контуре либо провайдер из `config/read` отличается от `modelProvider` потока); чтение лимита — `ModelAdmission::from_home` один раз в `CodexControl::open`.
- **Контекст.** Нарушен контракт «create, ждущий аренду модели, — job в состоянии queued». Ветка не влита.

## 2026-12-06 — `stop` на выполняющемся потоке codex: `native_interrupt: not_sent`, ход не прерван

- **Симптом.** `stop` по codex-сессии с идущим ходом отвечает `native_interrupt: not_sent`: удержание (hold) ставится, а ход продолжается до конца.
- **Расположение.** Контур `stop` → `native_interrupt` канала codex (`crates/herder/src/adapters/codex/control.rs`); точное место не локализовано.
- **Воспроизведение.** create (codex-local) с длинным промптом → сразу `stop` по session_ref → в ответе hold есть, `native_interrupt: not_sent`; ход в `~/.codex/sessions/<дата>/rollout-*.jsonl` продолжается.
- **Контекст.** Наблюдено ведущим в смену 05–06.12.2026 при обрыве лишнего исполнителя (время и сессия не записаны). Обход — ручной обрыв хозяина (по контракту не считается падением). Не исправлено.

## 2026-12-06 — create: сессия подтверждена, промпт отказан адаптером (`adapter_refused`, retry forbidden) — остаётся пустая сессия

- **Симптом.** create с промптом, где приведён буквальный JSON-вид ответа инструментов (фигурные скобки, кавычки), дважды отвечает `create_outcome_unknown` (safe_same_key), затем тем же ключом — `create {effect: confirmed}` вместе с `prompt {code: adapter_refused, effect: none, retry: forbidden}`. Сессия создана и пустая.
- **Расположение.** `crates/herder/src/application/scoped_stop/mcp_create.rs` (create: отказ промпта после подтверждения сессии); точное место отказа не локализовано.
- **Воспроизведение.** create (codex-local, gpt-6.2-sol) с таким промптом: 06.12.2026 11:19–11:22, ключ `herder-admission-contract-20261206-8`, пустая сессия `session:9a13ca0040bc84f4f628d60742c26698`. Тот же смысл без фигурных скобок (ключ `-9`) прошёл: `session:94b146a14096fc7666e4be929196f7a5`.
- **Контекст.** Отказ похож на защиту от подложных результатов инструментов, но исход «сессия подтверждена, промпт не отправлен, повтор запрещён» оставляет пустую сессию и не называет причину. Обход — переформулировать промпт и взять новый ключ.

## 2026-12-06 — тест launches `oauth_lock`: ожидается 415, приходит 400 (красный и на main)

- **Симптом.** В наборе тестов `crates/herder-http` тест `oauth_lock` (фикстура OAuth-замка) ждёт от запроса ответ 415, а получает 400; набор заканчивается `18 passed, 1 failed`.
- **Расположение.** Тесты запуска `crates/herder-http` (фикстура `oauth_lock`); причина не локализована.
- **Воспроизведение.** `cargo test --locked --manifest-path crates/herder-http/Cargo.toml` на `origin/main` (51b021a1): тот же тест падает с 400.
- **Контекст.** Наблюдено исполнителем codex sol 06.12.2026 11:50–12:20 на ветке `feat/herder-autoparent-20261206` и на `origin/main` — одинаково, то есть ветка его не вызывает. Лид сам не воспроизводил. Не исправлено.

## 2026-12-06 — интеграционный тест zcode_callback_registration красный на main: «ZCode parent was not registered»

- **Симптом.** `cargo test --locked --manifest-path crates/herder/Cargo.toml --test zcode_callback_registration` на `origin/main` (69425d89): `0 passed; 1 failed`, паника в `tests/zcode_callback_registration.rs:228:5` — утверждение «ZCode parent was not registered».
- **Расположение.** `crates/herder/tests/zcode_callback_registration.rs:173-228`; регистрация родителя колбэка create для stdio-владельца (точное место в коде не локализовано).
- **Воспроизведение.** Команда выше по рецепту AGENTS.md (PATH с `~/.cargo/bin`, umask 077, приватный TMPDIR, модуль TypeScript): 06.12.2026 13:28 — падение на main; 13:27 — то же на ветке `feat/herder-autoparent-20261206` (b69fda6e).
- **Контекст.** Тест лежит вне набора `--lib`, поэтому гейт его не видел. Ревью astra приняло его падение за регрессию ветки автородителя; лид проверил базу — на main падает так же. Если тест прав, колбэки create для stdio-владельцев на бою теряют родителя. Не исправлено.
