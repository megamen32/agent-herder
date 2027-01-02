# Roadmap

- [x] #2088: заменить сравнение имени харнеса в ядре на capability адаптера для включения сохранённого MCP по отображаемому имени.
- [x] #2098: устранили рост legacy-файла `src/mesh/fleet-contract.ts`, замеченный Architecture guard: правила AHAP для адресов сохранены, устаревшие комментарии удалены.

- Веб-панель: добавить поле ссылки Claude и показать ход и результат `session_export`, включая непрочитанные чаты. Сейчас экспорт по ссылке доступен через MCP.
- [x] Canonical wait reconciliation decisions (PR #2186): extracted continuation capability, validation cancellation, unknown recovery, dependency selection and completion, trigger routing, delivery outcome and completion timestamp decisions into pure table-tested functions. Passive quiet/retry filtering now uses the pure `reconcile/decide.rs::next_check` decision; store read failures and uncertain deliveries remain eligible on the next ordinary two-second driver tick. Existing message/error text and persisted state are preserved. No independent per-rule deadline or scheduler was introduced; the next-check cadence remains owned by `automation_driver`.

[Сверка 27.12 после #1430: основания и следующий шаг по каждому пункту](docs/roadmap-20261227.md)

- [ ] #2248: вынести политику восстановления отменённых проверок из TypeScript в Rust. Оставить `merge-green` единственным диспетчером; порядок допуска в пачку, точный SHA и квитанцию повторного запуска сохранить.

## Очередь оставшихся задач (аудит 25.12.2026)

Порядок по пользовательскому эффекту и безопасности; подробные пункты ниже остаются источником требований. Активные исполнители продолжают свою работу; эта очередь не назначает дублирующих задач.

1. **Живая проверка восстановления:** после выката убедиться на настоящих чатах, что ask с неизвестным receipt находит свой промпт без повторной отправки (#1191), а ответ с оборванным потоком дочитывается один раз (#1199).
2. **Доступность интерфейса и доставки:** разбивать реальные `unavailable` операции веб-UI на отдельные проверяемые вертикальные срезы; проверять, что доказанный отказ до отправки не становится `outcome_unknown`; исправить несовместимый paired-выкат ChatGPT runner.
3. **Задержки и ресурсы:** остаток watchdog/read census и парковки старых чатов; чтение холодных вкладок и очистка сирот; наблюдаемость ожидания общего ресурса.
4. **Паритет и целостность:** старые unknown-черновики без текста — безопасное закрытие; оставшиеся ZCode/Hermes/Qoder AHAP-границы, разрешённые живые приёмки, внешние источники unfinished work; документированный остаток legacy TS.
5. **Операционная приёмка и отложенные решения:** установленные проверки, quota/reset-провайдеры, миграция storage при подтверждённом триггере, архитектурные рефакторинги и будущие даты. Не считать fixture/merged PR доказательством живой приёмки.


- [ ] Web UI on Rust herder-http (#761). Still open: permission requests of owners without `permissionReplyReadbackV1` and `permissionReplyDetailV1` still need the native window; interactive visualization graph (selectable message/file/subagent graph with time playback) is not ported — the served page lists the messages and says so. Attach buttons follow what each adapter declares (ChatGPT per chat, Z.ai since #1411); native Codex takes PNG, JPEG, WebP and GIF pictures and refuses other files; native Claude sends still refuse files. Session target to another host is declared without probing the directory.

- #761 attachment guard source/fixture: the composer needs the verified selected owner/host/session's explicit delivery capability, preserves unsupported attachment drafts/outbox entries and refuses before sending. The Rust message route now carries verified owner-bound uploads through the existing inline delivery contract (up to 16 files, 2 MiB total); unbound old uploads require reattachment. Synthetic acceptance is separate from live rollout.


- [ ] #504: [Move authority storage to PostgreSQL](docs/authority-storage.md) when a second writer host or sustained queue saturation justifies it. Move SQL behind domain operations before switching adapters.

- [x] #496: Persist pending limit-handoff escalation if the relay is still down at the create or callback deadline. Reconcile the human request by its original key after recovery before retrying.
- [x] #496: Extract the handoff recipe's retry, deadline and escalation decisions into pure functions with table-driven tests, keeping relay calls and clock reads at the edges. (PR #745)

- Set `AGENT_HERDER_STALL_WATCHDOG=auto` on each ChatGPT owner (maha and pro100) to discover registered sessions each tick. Only cached `running` sessions with a verified latest input qualify. Human stops and outstanding questions block recovery. Unset or `[]` disables monitoring; an explicit array limits it to the listed sessions.

- [x] ChatGPT stall watchdog: opt in through `AGENT_HERDER_STALL_WATCHDOG` on the owner, e.g. `[{"session_ref":"<registered session>","interval_secs":1800,"cooldown_secs":1800}]`. Both durations are optional; cooldown defaults to the sampling interval. Uses the existing automation tick and the mounted page cache. Only `continue` is enabled. After three attempts with no progress the next eligible sample creates a human request. Discover it with `human_request_get` using the session reference and `request_id: "pending"`; resolve using the exact returned ID.
  - Before rollback to a version without the watchdog, disable new targets and drain the current owner tick. In a read-only snapshot of the owner DB, inspect `SELECT setting_key AS session_ref,json_extract(value_json,'$.pending') AS request_key FROM settings WHERE scope LIKE '["stall",%' AND json_extract(value_json,'$.pending') IS NOT NULL`. Match each key against `settings` scope `stall:interrupt` and `intents.request_key` for that session and principal. Verify the native receipt or current input. For an acknowledged stop without confirmed continuation, or any uncertain effect, create a scoped `human_request` and record its ID with the operator before rollback. Never replay a key, clear a hold or discard the owner DB during downgrade.
- [ ] Stall watchdog follow-up: other harnesses must default to unsupported/Noop until they have individually verified passive observations and fenced interruption. Fresh-chat recovery is out of this PR: implement gate-aware `session_create` that inherits the original session's human-stop scope for both creation and first prompt; ordinary `session_create` currently checks only the global stop and treats the parent as attribution, not a fence. Account for legacy question/stop stores before enabling automatic effects.

- [x] ChatGPT auto-continue: a finished turn whose answer does not report completion gets «продолжай» on the same automation tick, without the 30-minute stall wait and without an interrupt. It needs `AGENT_HERDER_STALL_WATCHDOG` on the owner, applies to the adapters that declare `singleTurn` (ChatGPT today) and is on by default for sessions created with `on_complete=notify_parent` for a parent session. `AGENT_HERDER_CHATGPT_AUTO_CONTINUE=off` disables it, `=all` continues every registered session; `AGENT_HERDER_CHATGPT_AUTO_CONTINUE_LIMIT` caps consecutive continuations (default 20, reset by a newer human or parent input). Done means `ГОТОВО`, `Готово`, `ИТОГ`, `Итог`, `DONE`, `Done`, `COMPLETED` or `Completed` at a line start, a pull request link, or an explicit completion phrase. A person is asked through `human_request` with the last answer when the answer ends with a question that is not an offer to continue, when three answers in a row repeat the previous one, or at the limit. A human stop or an outstanding question suspends it; an empty answer is left to the parent callback.
- [x] Child sessions follow-up (#476, review round 3): when create names a claude.ai `sender` and the caller is also a bound session, keep the bound session as `created_by_session` and the claude.ai sender as `parent_session` (today the record keeps only the sender), without the creator scan notifying the enrolled turn twice.

- [x] ChatGPT model choice: the adapter selects any picker model before each send (decisions in `native/model_step.rs`, `model-picker.js` is DOM I/O only). Source: a session or workflow `settings.model` (forwarded only to adapters that declare `browserFeatures.modelSwitch`; other settings stay Codex-only), then the owner setting `AGENT_HERDER_CHATGPT_MODEL`, then `6.2 Sol Instant`. Empty or `current` keeps the page choice.

- [ ] ChatGPT foreign draft follow-up (#454): migrate the remaining browser draft decision/parser policy and JS tests to Rust; keep the existing browser DOM bridge limited to observation/mutation. Separate confirmation of attachment loss from formatting loss; support the canonical events-only producer configuration. Make the reservation replacement retryable only with a durable pre-click refusal proof; do not silently allocate for an arbitrary missing reservation. Do not send live ChatGPT messages in acceptance tests unless separately authorized.
- [x] ChatGPT Maha: guard against new adapter JavaScript files in CI; keep rendered receipt policy in Rust and browser expressions limited to DOM I/O (#416). (PR #748)

- [x] Panel listing: moved cache replacement, retention and invalidation out of the async worker into a pure, table-tested policy (#353).

- [ ] ChatGPT Maha: verify recovery after a lost anchor and stage-specific pre-send refusals on the installed native adapter, without replaying uncertain sends.

- [ ] Rollout: [import legacy cadence rows](docs/cadence-scheduler.md) on each owner and verify the first wait receipt before retiring the fenced store.

## Active P0 — Agent Herder: unified process leases and native resume (handoff 2026-11-15)

- [ ] **Закончить внедрение единого Herder (`resource` + `automation`), без standalone Agent Resume scheduler.** Автопродление lease вне LLM, durable process receipt и ровно одно возобновление исходной сессии. **Полный handoff:** [`docs/implementation/process-leases-handoff-20261115.md`](docs/implementation/process-leases-handoff-20261115.md). [Архитектурный план](https://chatgpt.com/space/page_835ee164266081918e5e4297ac92a2a3).
- [x] **Основа внедрена:** canonical resource ledger v2 (27 ресурсов / 28 mappings), миграция шести authority, сохранение UNKNOWN/трёх чужих holds; OpenCode process→renew→single wake E2E — PASS.
- [ ] **P0 / Reconcile & ZCode:** заново сопоставить live TS/native SHA, `main`, PID и claims (срез 15.11 ~04:30 уже может устареть). Проверить оригинальную задачу `a0ede4a0a45666d18b4d23353ade599d` без replay; затем доказать **один** ZCode native wake/input/assistant turn и idle.
- [ ] **P0 / Rollout & acceptance:** при необходимости парно обновить TS+Rust под новым release claim (не fence 122); проверить Codex, поддерживаемые OpenCode, ZCode, ChatGPT/browser и Hermes по реальному native admission; исключить второй scheduler. Зафиксировать production receipts, commit/push и release cleanup.
- **DoD:** работающий production Herder, единая authority, E2E каждого фактически поддерживаемого harness, no duplicate spawn/wake и сохранённые UNKNOWN; неподтверждённые harness явно отмечены.

## Proposed

- Proposed (ChatGPT browser runner, rest after the 24.12 live work): (2) The stall watchdog does not read the page script's ring: a person writing into an old chat (no send of ours) or a tab appearing wakes the session only at its next `due` (at most 30 min for chats last sent to a day ago, #1026); wake it from the ring. (3) `held` (human stop) is still checked after the chat read (it needs the write gate, whose wait counts as a fail-open miss): count the gate miss separately and move the check before the read. (4) The read census (#1016) logs only reads that pass `owner_reads`; the reads of the stall watchdog and the callback scan go through the core's own AHAP adapter and are not counted there. (6) Read tabs (`readtab:N` in `tabs-*.json`: 9 on maha, 8 on pro100) are kept as the reading cache; a cleanup at runner start needs a rule for how long an unused one stays. (7) Our own implicit leases: the bridge hands a call without `leaseId` a lease of the caller's client id (6 h before 0.8.5, 5 min after); no runner path does that, but another client under the same id does: find who.

- Proposed: the stall watchdog's remaining reads of old chats: sessions with `continuation` on are looked at every `auto_continue::POLL` ramp, and the fail-open step resets `failures`, so a chat with no mounted tab is read again about once a minute. Park it after N misses like `park::park_until` does for sessions the watchdog can do nothing for.

- [x] Auto-continue: после явного финала («ГОТОВО», «Готово.», pull request link, см. `DONE` в `domain/auto_continue.rs`) сторож иногда шлёт ещё одно «продолжай» (живая проверка на maha-srv). Вероятная причина: слепой путь `domain/unobserved.rs::decide` (`snapshot_unobserved_continue`) не знает, что последний прочитанный ответ уже финальный, потому что решает только по `skips/status/actionable/blind_secs/continued`. Исправление: запомнить в состоянии сессии факт «последний наблюдавшийся ответ финальный» (флаг рядом с `blind_since`, файл `domain/auto_continue.rs` сейчас ровно на пределе, поэтому сначала вынести часть History в отдельный модуль), передавать его в `decide` и возвращать `Wait`; fail open: без наблюдавшегося финала поведение прежнее. TDD: интеграционный сценарий в `tests/canonical_waits/auto_continue.rs` («финальный ответ, затем слепое окно → не продолжать») и строки таблицы в `unobserved.rs`. (PR #732)
- [x] `deliver_message` в простаивающую сессию pro100-srv с новым `request_key` вернул `idempotency_conflict` (`effect unknown`, `retry forbidden`), сообщение не появилось в транскрипте (находка живой проверки Instant-кодинга). Выяснить, по чему считается конфликт (ключ по сессии, тексту или payload hash) и почему новый ключ конфликтует с чужим intent; fail open: не запрещать повтор молча, а сообщить причину и разрешить продолжить с предупреждением. TDD: интеграционный тест на границу `deliver` с двумя ключами на один payload и чистая функция решения о конфликте. (PR #736)
- [x] Восстановление неясного create теряет enrollment колбэка: create вернул `outcome_unknown`, через ~10 минут recovery подтвердил (`ack_recovered: true`), но `callback.state=unsupported reason=no_callback_route`, а при обычном успехе было `enrolled/claude_web` (сессия `60db04e0…`). В `mcp_create.rs` enrollment выполняется только на ветке `Admitted` с `recovered = false`/сохранённым sender; для восстановленного create sender берётся из attribution (`callback_target`), и при потере записи (см. #675) enrollment не создаётся. TDD: интеграционный сценарий «create unknown → recovery → enrollment сохранён» и чистая функция выбора callback target; fail open. (PR #735)

- [ ] **Установить семантический автопилот Codex после автопродолжателя и проверить его на рабочем сервере.**
  - [x] Rust восстанавливает прерванный ход Codex на сохранённой модели. Стенды Codex и OpenCode сверяют нативную квитанцию, проверяют разрешённый запасной маршрут и отсутствие повторной отправки после перезапуска. [Codex](tests/native/codex_recovery_stand.py) · [OpenCode](tests/native/opencode_recovery_stand.py)
  - [x] Судья получает поручение, уточнения человека и последний завершённый ответ явно включённого чата. На стенде пропущенный пункт привёл к одному продолжению. На полный ответ судья вернул `done`, после перезапуска число отправок сохранилось. Проверены ручная остановка, ожидание решения человека, активная цель Codex и потеря подтверждения. [Правило Rust](crates/herder/SESSION_AUTOPILOT.md) · [Нативный стенд](tests/native/codex_autopilot_stand.py)
  - [x] Установщик принимает профиль судьи при действующем восстановлении. При совместном обновлении он проверяет область автовозобновления и совпадение реестров ручных остановок.
  - [ ] Проверить на установленной версии, что инспектор и `/autopilot on|status|off` управляют одним правилом через действующий Rust-процесс. Выбор чата должен сохраняться при перезапуске. Режим `self` и полные цели продолжают обслуживаться их текущим исполнителем.
  - [ ] Получить в тестовом чате квитанцию продолжения от установленного Herder со штатным судьёй. В проверке 21 ноября судья вернул HTTP 429 с кодом 1113, квота Z.AI исчерпана. В тестовом чате было ноль автоматических отправок. Проверка повторного запуска после сбоя Codex работает независимо от доступности судьи.

- [x] Context-mode-backed transcript retrieval — completed 2026-07-30; Agent Herder now uses bounded Context Mode-style local ranking for `query` or lead `need`.
- [x] Workspace-scoped canonical transcript archive — completed 2026-07-30; raw-source archive, CWD isolation, retention, and navigation are available.
- [x] Simplify transcript access to raw export plus permanent navigation card — completed 2026-07-30; `export_transcript` supersedes internal context ranking and transcript search.
- [ ] Event-driven ChatGPT `E-Frontier` secretary loop — proposed 2026-08-10; Telegram DM/group inbound event -> durable dedupe/wake -> authenticated Mac mini browser worker -> ChatGPT session continuation. Plan selection and browser/source gates pending.
- [ ] quota-lens forecast v2 — proposed 2026-09-06; user request: more realistic ETA than gaussian point estimate. Tier 1 (do when quota history ≥ 3 days): interval forecast instead of point (median + 80% band from pairwise rate spread), robust burn-rate (Theil–Sen or trimmed mean) instead of gaussian mean, hour-of-day burn-risk heatmap from accumulated history. Tier 2 (only after 2–3 weeks of data): empirical-Bayes hourly rate priors (Gamma, shrinkage to global mean) → posterior ETA distribution; day-of-week factor only if variance decomposition shows effect. Rejected for now as premature: full MCMC/Kalman/ML.

## Backlog

**PR #474 — аварийное завершение herder-http и откат**

- [x] #1464: в изолированном Linux-тесте очистку трёх привязок остановили перед второй операцией и искусственно вызвали истечение общего лимита. Процесс завершился с кодом `124`. В доступный канал stderr попали имена только второго и третьего журналов. Родитель перечитал с диска `Stopped`, `PanelActive`, `PanelActive` (`c24f51b42`, CI `161077619042`, `finish_reports_only_unfinished_journals`).
  - Доставка сообщения не гарантирована. Между записью `Stopped` и обновлением счётчика список может ещё включать завершённую привязку. Фазы сверять по журналам на диске.
  - [ ] Проверить на установленном herder-http срабатывание штатного таймера при зависшей очистке тестовой привязки.
- [ ] Обеспечить откат на бинарник до исправления: он сам не восстанавливает `PanelActive`. Перед его запуском сверить осиротевшие записи совместимой версией под эксклюзивной блокировкой и проверить переход в `Stopped`. В тесте подтвердить запуск старой версии после аварийного выхода и сохранность lease живого владельца.

- [x] Remove existing unused-code warnings in browser tab selection and workflow startup reported by `cargo check --bins`.
- [ ] **2026-12-12 Нарезка файлов больше 800 строк** (жёсткий лимит в `AGENTS.md`). Начинать только после завершения разбора всех открытых PR и веток, чтобы не плодить конфликты. Один файл или связка за PR, без смены поведения, поведение сначала фиксируется тестом; рутину делает исполнитель Luna/Terra. Первый кандидат: `crates/herder/src/workflows.rs`. Список кандидатов в описании PR #306.
- [ ] 2026-11-24 Двухэтапные ответы между сессиями: по умолчанию ранний реальный текст и итоговый ответ; `expect_reply=false` отключает оба и напоминания. При отсутствии итога существующий хук напоминает получателю ответить и подсказывает точный способ. Только текст assistant, с корреляцией и дедупликацией через существующие delivery/reply_to; без циклов ответа и второго планировщика. Поручение владельца 10.11.2026, план `20261107-herder-v1-core`, `SESSIONREPLIES13`.
- [ ] **2027-01-16 Связь последнего редактирования файла с сессией.** Добавить read-only просмотр того, кто последним изменил файл в рамках Agent Herder: путь, время, session/harness/host identity, change provenance и источник уверенности должны связываться с фактическим file event или commit, а не угадываться по имени агента. Предусмотреть запрос «кто последний редактировал файл?» и переход к связанной сессии/её receipt. Это будущая roadmap-задача; в текущем цикле реализация, схема хранения и runtime hooks не меняются.
# Browser tab ownership follow-up

- ChatGPT's bezbrowser transport uses the shared `crates/herder/src/adapters/browser/page.rs` connection, not the browser-chat parent sender. Apply the same remembered-tab/owner-label resolver there, including restart recovery, deterministic handling of duplicate owned tabs, and lease renewal without closing the owned tab. Preserve its existing session and target identity guarantees and add focused pure decision tests before changing the shared transport.

# Workflow step/resume/leader follow-ups (PRs #273, #274; 2026-12-11)

- [x] Тесты: `exported_cpu_budget_survives_prior_global_this_assignment` (limits после присваивания через `globalThis`) и `rerun_nonzero_frontier_invalidates_downstream_even_with_same_dependency_digest` (ненулевые `rev`/`issued_rev`, значение B и ключ C не меняются). Обе проверки отдельно прошли на `8c6d9f1` (1/1 каждая).

Из плана [`docs/plans/workflow-step-resume-leader.md`](docs/plans/workflow-step-resume-leader.md):

- [x] Основной PR C (leader): #288 реализовал JSON-вопросы дочерней сессии, ответ лидера в ту же сессию, эскалацию человеку и очередь вопросов; #342 исправил зависание параллельных вопросов. Тесты `leader_answers_child_question_in_the_same_session`, `escalated_question_resolves_through_workflow_answer`, `question_without_leader_waits_for_the_human`, `two_questions_to_one_leader_are_serialized` сохранены в `workflows/tests/question_leader.rs`. Вопрос дочерней сессии OpenCode через её собственный инструмент ведущий отвечает в том же ходе (`workflows/tests/question_form.rs`). Перенаправление собственного `human_request` ребёнка из C1 не сделано.
- [ ] Вывод JSON Schema из `ask<T>` (остальное из PR D / E сделано или больше не нужно).

# ChatGPT answer-ready follow-ups (PR #284; 2026-12-12)

- [x] #1458: если после двух попыток освобождение вкладки не подтверждено, `shutdown` и `finish` возвращают `Unavailable`. Повторный вызов сохраняет ошибку без новых попыток. Проверено на стенде для рабочей, опорной и ранее использованной вкладок. Замечание к #1385.
- Живая проверка: после деплоя herder проверить событие `answer-ready` на настоящем ответе ChatGPT во вкладке herder в Profile 4 (userScripts: available) и записать результат.

# ChatGPT browser harness: остаток после стабилизации maha/pro100 (2026-12-20)

Сделано (PR #753–#828): create/привязка (текст, MAIN-событие), параллельные create без очереди, чтения несмонтированных чатов через читающую вкладку (одна на профиль, закрытие при простое), пауза профиля по 429 с коротким стартом от `Retry-After`, интервал 15 с между сетевыми чтениями, `turn` (running/ended) из потока страницы в статусе сторожа, диагностика `cooldown armed via=…`.

- [x] Dots: Dot — сессия `dot_<prefix>_<id>` (страница `/dots/<prefix>~<id>`, prefix — UUID или 64 hex), в списке первой (`/backend-api/tbo`, раз в 10 мин на вкладку), чтение комнаты `messaging/rooms/<id>/messages` через гейт 429 (при кулдауне — строки открытой страницы), отправка в странице Dot с квитанцией по новой своей строке; фейковый Dot в CI (`tests/native/dots_smoke.py`). Тесты только на pro100 (комната одна на аккаунт).
- [ ] Уникальные маркеры в промптах create (сейчас привязка по тексту первого сообщения; одинаковые тексты двух create различает только порядок событий).
- [ ] Автопилот (herder-http, passive read): читать холодные чаты по одному и не чаще, чем раз в 15 с на профиль (межпроцессный интервал уже есть); использовать `turn` вместо угадывания по DOM.
- [x] Красные тесты на main (2026-12-20): `owner_disarm*` (#824, umask) и `adapter_lease` crash (#830) исправлены; случайные падения на 104 потоках (`codex::…::turns`, `process_resources::declarations_are_advisory…`, `automation_jobs` reopen, `enroll` lock_bounded) — одна причина: `flock` держит копия дескриптора у форкнутого, ещё не exec-нувшего потомка другого потока. Общий `application::lock_blip::try_lock` (ограниченное ожидание; настоящий держатель всё равно получает `WouldBlock`) подключён в этих местах; полный `cargo test --lib` на 104 потоках 10 из 11 раз зелёный. Остальные `try_lock` этого же вида (автопилотные/ownership) переводить на хелпер по мере появления флаков.

## Остатки ревью #248/#275
Пункты ниже остались после проверки замечаний PR #248 и #275 по текущему коду. Ссылки ведут к исходным ревью; причины сохранения указаны у каждого пункта.

### PR #248 — workflow management UI/runtime

### PR #275 — session search
- **Не сохранять текст наблюдения без разрешённого экспорта:** для новых status/observation текст больше не индексируется, а явный export индексируется после успешного archive. Оставлено: политика и безопасное удаление уже сохранённых наблюдений требуют отдельной миграции с различением происхождения записей, которого существующая схема не хранит. [Aggregate review #275](https://github.com/megamen32/agent-herder/pull/275#pullrequestreview-6314529301)

## Остатки ревью #521 (аренда: кто держит)
- **Текст цели для релиз-моста:** `purpose` сейчас передаётся только через `resource_acquire` (`info`); TS-клиент релиза его не отправляет.

## Разбиение файлов: остаток смешанной логики

## Разбиение файлов: остаток смешанной логики (codex control)

## Разбиение файлов: остаток смешанной логики (owner_launch)
- **`owner_launch/app.rs` (`OwnerApp::call`):** remaining route decisions and effects still share the dispatcher; continue extracting decisions without changing check order.

## Разбиение файлов: остаток смешанной логики (project_release_bridge)
- **`Bridge::handle`:** решения маршрута release, очереди, занятости, отключённого режима и повтора вынесены в `project_release_bridge/release_decide.rs` с таблицами тестов; эффекты оставлены на краях.

## Разбиение файлов: остаток смешанной логики (process/storage)

## Разбиение файлов: остаток смешанной логики (owner_multi)
- **`owner_multi.rs` (`MultiOwner::route_call`):** корень сведён к 127 строкам. Выбор ветки и владельца вынесен в чистые функции `owner_multi/route_decide.rs` (таблица в `route_decide_tests.rs`), сборка ответов и слияние строк списков в `owner_multi/route_assemble.rs` (тесты в `route_assemble_tests.rs`). Решения fanout (ошибки начальной и последующих страниц, лимит пагинации, итоговый отказ и момент cleanup) вынесены в `owner_multi/route_listing_decide.rs` с таблицами в `route_listing_decide_tests.rs`; I/O остаётся в `route_listing.rs`. Эффекты также в `route_effects.rs`. Осталось смешанным: (1) `chat_registry::project` пишет архив дублей в БД внутри сборки списка; (2) `route_effects.rs::await_workflow`: дедлайн и ветка отмены зависят от часов и `ctx.ct`; (3) выбор владельца по ACL (`owner_reads::authorize_reference`, `by_session`, `resolve_native`) читает базу на каждом шаге, поэтому решения принимаются по результатам чтения, а не до него.

## Разбиение файлов: остаток смешанной логики (mcp_create)
- **`scoped_stop/mcp_create/port.rs` (`ApplicationPort::call`):** решения о допустимости target/project, child create, sender, prompt, request key, service tier, named create, admission errors, queued failures, completion opt-out и выборе синхронного/ограниченного/отложенного пути вынесены в `port/decide.rs` с табличными тестами в `port/decide_tests.rs`. Эффекты БД, admission reservation, runtime, создание и callback остаются в порту. Сохранено историческое поведение, включая whitespace-only root prompt, byte-length request key и неизвестный результат queued create с `effect=unknown`.

## Разбиение файлов: остаток смешанной логики (scoped_profile)

# Остатки ревью PR #493 (квоты по аккаунтам; 2026-12-18)

- [ ] OpenCodex остаётся `stale` из-за `hub_relay_credential_unavailable` (herder не получает relay-доступ); неактуально, пока лимиты opencodex недоступны.

# ZCode AHAP: остатки PR-F (Writer в бинаре `herder_zcode_ahap`)

- [x] Стоп-удержание (human stop) подключено к бинарю через файл TS-стора (`AGENT_HERDER_HUMAN_STOP_STORE` или `~/.local/state/agent-herder/human-stops.json`), а не через ScopedAuthority. Чистый разбор `zcode/human_stop.rs` повторяет `parseHumanStopFile` и `isHeld`: весь файл строго валиден, первая запись `(harness, id)` решает. Файл читается на каждую проверку, без кэша. Нет файла: не удержана. Повреждённый или нечитаемый файл: отказ в отправке с причиной (как TS, который бросает ошибку). Для `queue`, `steer` и sync удержание проверяется до любого native-чтения. Интеграционный тест `zcode_ahap_writer_stdio` на собранном бинаре с фейковым сервером ZCode: удержанная сессия не открывает native, свободная доходит до WebSocket. Отличие от TS: `Date.parse` в TS мягче, Rust принимает только RFC 3339 (лишние отказы, не пропуски стопа). Вопрос к владельцу: AGENTS.md велит fail open при неизвестном состоянии, а здесь отказ сделан намеренно по заданию (стоп важнее доставки); решение нужно подтвердить.
- [x] `AGENT_HERDER_HUMAN_STOP_STORE` добавлен в унаследованные переменные раннера (`adapters/ahap/env.rs`). Раннер стартует с `env_clear`, без этого путь стора с herder-сервиса не доходил бы до `herder_zcode_ahap`, и стоп читался бы из пути по умолчанию.
- [x] `AHAP_ZCODE_CREATE_MODEL` больше не отключает запись: pin проверяется по нативному каталогу (`model-selection.getView`) до `createSession` и добавляется в аргументы с уровнем рассуждения (`create_model::with_pin`). Не проверено на живом сервере.
- [x] Вложения (`options.images`) доходят до envelope Writer и холодного пути: `send_attachments::with_attachments` вызывается в `queue/delivery.rs::stage` после `envelope`, отказ несёт причину (`send_attachments::refusal_reason`). Холодный путь проверяет список до журнала и подъёма: `send_attachments::check` в `write_serve::cold` (отказ с причиной, без `Store::send`; тест `a_cold_send_with_an_attachment_without_a_path_is_refused_before_the_journal_and_the_boundary`). `Reject::Attachments` удалён. Картинки без `queue` идут Writer-маршрутом, как в `send_plan` и TS (`requestedDelivery` = `steer ? guide : queue`). Тесты `zcode_send_rest_stdio.rs`.
- [x] Sync-путь (`queue: false`) идёт через fenced `Store::send`: pending/Draining/стейл-журнал блокируют отправку, запись остаётся для `getMessageAdmission`. Неоднозначный исход (timeout, потеря сокета, ack другой сессии) остаётся pending и сверяется, не повторяется. Сверка `getMessageAdmission` снимает pending только при доказанном admission (native events); отсутствие доказательств оставляет pending, журнал тогда занят до ручной сверки.
- [x] Sync-путь ждёт старта хода (`send_sync/turn.rs::decide`, опрос `readSessionEvents` после базовой линии `readSession` в `send_sync.rs::send_and_await`, один бюджет 15 с от начала базовой линии на всю операцию: каждый вызов ограничен дедлайном (`Bounded`), чтения получают остаток; отправка, не завершившаяся к дедлайну, даёт исход неизвестен (pending), до отправки бюджет исчерпан: отказ без отправки; принятый вход при исчерпании бюджета возвращается pending без чтения; решения в `send_sync/budget.rs`; внутри 20 с RPC владельца, опрос 250 мс) и возвращает `nativeInputMessageId` из локальной БД (`send_sync/native.rs`, как `zcodeNativeAdmission`). Провал хода после принятия отвечает `admitted: true, nonRetryable: true` и не повторяется. Не портировано: при ошибке чтения событий TS переходит на локальную БД и снимок (`eventHistoryUnavailable`); здесь опрос продолжается до дедлайна, затем `pending`. Без базовой линии (чтение сессии не удалось) события читаются с начала окна.
- [x] Драфт-authority в `queue/delivery.rs` (`invoke`): `Subscription::attach` возвращает соединение вместе с ошибкой. Отказ attach делает только чтение и регистрацию слушателя, native-команды не было, поэтому authority черновика возвращается в карту. Стоп-проверка идёт до изъятия черновика. Тест `a_refused_attach_keeps_the_owned_draft_for_the_next_send`. Тесты `delivery.rs` перенесены в `queue/delivery_tests.rs` (чистый перенос), файл стал 449 строк.
- [ ] Наблюдение падения супервизора (`Writer.crash`) и `workspaceCrashBoundary` не подключены: `crash` всегда пусто.
- [x] Супервизор должен задавать `AHAP_ZCODE_STATE_DIR` и `AHAP_ZCODE_LEASE_GENERATION` для своего поколения (PR-I). Без них процесс отдаёт только чтение. Сейчас никто их не задаёт: `herder-http` (`production.rs`, `adapter_profile.rs`) стартует журнал Rust-владельцем, но дочерний AHAP запускается через `external_registry::Candidate` со статическим окружением (`env_clear`, registry entry), где поколения нет. Статическое значение поколения не подходит: после следующего старта оно расходится с журналом и запись молча закрыта. Нужно решение архитектуры: (а) передавать поколение и каталог при каждом старте через spawn-замыкание `Store::start`, (б) отдельный поставщик окружения на поколение. Allowlist в `bindings.rs` без этого не меняется. Решение: владелец на каждом старте проходит `application/adapter_lease/claim.rs` (чистый план, блокировка `<resource>.writer.lock` передаётся раннеру и живёт, пока жив раннер) и передаёт поколение и каталог через `AHAP_ZCODE_*`; при отказе раннер только читает, причина в stderr владельца. Декларация `lease_writer` в профиле адаптера, форма без `ahap_script` для Rust-бинаря.
- [x] Smoke без нативного сервера: отказ записи при владельце журнала не Rust; удержанная сессия отказана до native, свободная доходит до авторизованного WebSocket фейкового сервера (`tests/zcode_ahap_writer_stdio.rs`). Фейк не шлёт host hello, поэтому отправка до ответа не доходит. Живой путь `sendMessage` на dev-инстансе не проверен.
- [ ] Живая приёмка не пройдена: follow-up PR (review-fixes для #855, #862, #864) проверен юнит-тестами и `cargo check --bins`, но не на dev-инстансе ZCode. Приёмка выполняется отдельно через тред выкатки. Не объявлять ZCode writer готовым до неё.
- [x] Follow-up ревью #855/#862/#864: буферизация кадров слушателей во время RPC (`connection/frames.rs`), регистрация новых сессий до native-отправки (`Registrar`, дедуп по id), повторная проверка gate после resume в `send_sync`, пустой `images: []` нормализуется, `AHAP_ZCODE_CREATE_MODEL` и не-каталог `state_dir` отключают запись. Решения вынесены в чистые функции `write_route::plan` и `write_route::settle`.

# ZCode AHAP: остатки PR-G (холодный handoff `sendHerderQueuedMessage`)

Покрыто: чистые решения в `cold_send.rs` (допуск запроса, стоп-удержание, idle-проба, prepared-доказательство, `after_send`), план порядка доказательств и формы квитанций в `cold_handoff/plan.rs`, эффект-край `cold_handoff.rs::prepare` (preflight, live-проба, стоп, `QueueSubscription::open` как граница, два post-boundary доказательства с `fresh_queue` между ними), `cold_read::read_live` и `QueueSubscription::{open_cold, queue_json, fresh_queue}`. `open_cold` подписывается без предварительного чтения загруженного рантайма, как TS `openOwnedQueueSubscription`. Внутри lease отправки нет: `prepare` возвращает `Prepared` с открытой подпиской.

- [x] Отправка внутри lease: `cold_handoff/send.rs` выполняет Writer-путь (`Writer::stage` и `Writer::native`, та же точка envelope, fence и квитанции) на подписке из `Prepared`, `cold_send::after_send` решает исход, подписка закрывается на всех путях. Неизвестный исход остаётся pending в журнале и не повторяется; повтор того же inputId отказан до пересечения границы (`repeats`). Тесты `zcode_cold_send_stdio`: принята и записана в журнал; потеря соединения после отправки → pending, без повтора; сбой после границы → pending; удержанная холодная сессия не открывает native.
- [x] Ограждение до подъёма: ключ конверта (`delivery::cold_key`) записывается в журнал через `Store::send` до `prepare`. Занятый, закрытый (pending другого входа, не Active, другое поколение) или чужой журнал отказывает с причиной (`cold_handoff/send.rs::gate`) без вызова подъёма. Доказанный отказ до границы (`prepare` вернул `Refused`) снимает отметку через `Store::reconcile` + `Step::ConfirmedAbsent`, тот же inputId повторяем. Неизвестный исход после границы остаётся pending. Тесты `zcode_cold_send_stdio.rs`: занятый журнал, отказ до границы с повтором, потеря связи после отправки.
- [x] Полномочия холодного пути: `delivery::Authority::Prepared` принимает состояние, которое доказал `cold_send::prepared` (в том числе восстановленный draft). Предикат `Authority::Loaded` живой отправки не изменён. Тест `a_restored_draft_is_sent_and_recorded`.
- [x] Маршрут: `sendMessage` с `queue: true` для холодной (не загруженной) сессии идёт через handoff, для живой остаётся Writer (`write_route::residency`, чистое решение; край в `write_serve`). Источник стоп-удержания подключён (#974). Пункт `steer` и sync для холодной сессии по-прежнему отказываются с причиной.
- [x] Объявление: `nativeAutomaticContinuation: cold-queue-subscription-v1` и `getQueuedContinuationState` объявляются вместе с записью (`bin/herder_zcode_ahap.rs` задаёт `cold_queue`); TS объявляет то же при `nativeColdContinuationSupported`. Синтетическая метка больше не перетирает явно заданное значение (`ahap_dispatch`).
- [x] Ветка черновика: после отказа attach тот же Writer принимает повторный ввод в тот же черновик. `a_refused_attach_keeps_the_owned_draft_for_the_next_send` в `crates/herder/tests/zcode_cold_send_stdio.rs` проверяет одну отправку. Отказ самого ZCode после attach — отдельный пункт ниже.
- [ ] Первое сообщение нового черновика, от которого ZCode явно отказался (`failed`/`modelUnavailable`): причина видна, журнал свободен, но authority черновика не возвращается, и следующий ввод в эту же пустую сессию отклоняется. Обход: создать новую сессию. Нужна живая проверка, остаётся ли нативный черновик черновиком после отказа (#1006).
- [ ] Отправка в занятую сессию ZCode: текущий исходный путь допускает Queue при объявленной доступной очереди даже без `getCoordinationActiveTurnId`; точный Current требует доказанного хода. Добавлен синтетический scoped-owner тест `loaded_busy_zcode_queues_once_without_inventing_a_native_turn`; живая проверка не выполнена.
- [ ] Живая проверка `prepare` на dev-инстансе не выполнена. Юнит-тестов на край нет (нужен настоящий WebSocket-сервер ZCode); покрыты решения `plan.rs`, `cold_send.rs`, `queue_json` и `snapshot_json`.

### Tab capacity vs the autopilot (22.12)
- ChatGPT profile tab limit is 12 (was 8): at eight, a chat created for the autopilot lost its tab to capacity eviction before the autopilot's one-chat-per-sweep read reached it (maha -8, `tab-capacity.log` 06:12:45Z `close … (Unread)`).
- Done (22.12): the autopilot publishes the chats it still works through (open run, queued start or run state) as a pin set per browser in the shared runtime directory (`adapters/browser/tab_pins.rs`, ten-minute deadline, refreshed every tick); capacity eviction never closes a pinned tab and asks the owner when only pinned tabs remain.
- Proposed (B): discovery reads a bound chat that has no tab through a short-lived read tab (as the ask does), not only the chats open in the profile; needed after a browser restart, which loses every tab. Watch the 429 budget (`read_gap`).

### Экран «начато, но не закончено» (22.12)
- [ ] Источники незавершённой работы (`crates/herder/src/adapters/unfinished/`) читают файлы харнессов напрямую. Внешний адаптер отдать свои цели и дела пока не может: нужен метод в AHAP.
- [ ] Цели Claude Code снаружи не видны: локальный источник читает задачи из недавних транскриптов, а не цели. Hermes, Qoder и MiniMax не подключены. Дела проекта из OpenChamber (`context.json`) — отдельный источник, не замена целям Claude Code.
- [ ] Экран видит хранилища только той машины, где работает herder-http. Не считать пустой список доказательством отсутствия работы в удалённом или неподключённом харнессе.

Сверка 31.12.2026, server-100, установленный `herder-http` из `6b9317653`:

- [ ] **W108/W182, автовосстановление.** Сохранённая проверка [#931](https://github.com/megamen32/agent-herder/pull/931) подтверждает отсечку по последней работе, а не по времени неудачной попытки. `only_recent_work_may_be_continued` допускает ровно 60 минут и отсекает 60 минут + 1 мс; без отметки последней работы запуск не допускается. На server-100 изолированный экземпляр того же `herder-http` с локальным имитатором OpenCode при пороге 60 минут отправил продолжение только записи возрастом 59 минут (записям 61 и 121 минуты — нет). После замены `session-autostart.json` на порог 90 минут следующий проход **того же PID** отправил продолжение записи 61 минуты. Запись 121 минуты была видна в `/api/unfinished` и не получила ни одной отправки; боевой порог не меняли. Горячая смена подтверждена; неизменность всех ранее отсеянных записей при увеличении порога **не выполняется**. Если запись, однажды отсеянная по возрасту, должна оставаться только на доске до ручного запуска, нужна отдельная фиксация этой отсечки, а не повторная проверка того же поведения.
- [ ] **W109, живой список.** Установленный маршрут читает локальные Codex, OpenCode, ZCode, Claude Code и OpenChamber; ChatGPT читает состояние автопилота. Сохранённый HTTP-тест покрывает строки этих источников, кроме ZCode: для него проверено отображение ошибки чтения. На проде запрос `GET /api/unfinished` без SSO вернул редирект на вход (302); изолированная строка OpenCode выше не заменяет живые данные. На проде настроен делегированный SSO-читатель, но в этой сессии не было входа под ним. После входа проверить строки по каждому подключённому источнику, включая исправный ZCode, отдельно от `degraded` и отсутствующих источников выше.
- [ ] **W114, один список «что осталось».** [#1982](https://github.com/megamen32/agent-herder/pull/1982) добавляет `unfinished-review` с маршрутом Luna → Haiku; на установленной версии его нет. Синтетическая проверка из PR не заменяет живую сводку. В проверенной ревизии PR `30e21419e` [подтверждено замечание ревью](https://github.com/megamen32/agent-herder/pull/1982#discussion_r5094906498): пустой `left` не сохраняется: после исчезновения сессии из очередной выборки старая строка может вернуться. После исправления и выкладки нужен результат одного прогона по нескольким брошенным сессиям: выбранная дешёвая модель и единый список со ссылкой на каждую исходную сессию.

Сверка 01.01.2027, server-100, установленный `herder-http` из `d9cc856cd`:

- [ ] **W108/W182.** Исправление сохраняет нижнюю границу времени работы при изменении порога через экран или `PUT /api/session-autostart`, в той же записи настроек. Сдвиг порога больше не должен возвращать ранее отсеянную работу; ровно 60 минут по умолчанию допустимы, 60 минут + 1 мс — нет. После выкладки повторить на изолированном экземпляре через API (не подменой JSON): проверить старую цель на доске и отсутствие отправки до и после увеличения порога, не меняя боевые настройки.
- [ ] **W109.** Публичный `GET /api/unfinished` без SSO вернул `302`; списка по харнессам это не подтверждает. С разрешённым SSO-доступом сохранить число строк и признаки `degraded` по Codex, OpenCode, ZCode, Claude Code, OpenChamber и ChatGPT. FastAgent и Z.ai также не имеют отдельного источника в этом маршруте.
- [ ] **W114.** `unfinished-review` уже входит в релизный состав (синхронизируются ранее сохранённые копии; новые не создаются). Исправлено сохранение пустой сводки. Чтение сохранённых запусков штатным локальным MCP-клиентом в этой сессии получило `403`; факт живого запуска не подтверждён. После выкладки прочитать квитанцию одного прогона по нескольким брошенным сессиям: фактическая модель и единый список с идентификаторами источников. Пустая сводка или один исходник не закрывают проверку.

### Удаление TS-адаптеров Hermes и Qoder (23.12)
- [ ] Канарейка Hermes переведена на AHAP (`scripts/native-hermes-herder.mjs` говорит с `herder_hermes_ahap` по JSON-RPC, `native-hermes-canary.py` считает хеш бинаря). Живой прогон на сервере-44 не делался. Проверить на стенде. Отличия от TS-версии: терминальное событие `nativeType` теперь `cli-completed` (TS давал `cli-exit`), проверка транскрипта идёт через `JSON.stringify`, потому что Rust отдаёт массив строк, а не строку.
- [ ] Hermes, Rust-паритет (`docs/plans/hermes-rust-parity.md`): в job-режиме нет `getRawTranscript` (нужен буфер stdout/stderr и `redactSensitive`), нет observation-фолбэка для чужого id в `getSession`/`listSessions`/`getSessionMessages`/`getTranscript`, нет чтения HumanStop-стора, нет `pending` в `getCoordinationMessageAdmission`, нет событий gateway и MCP-уведомлений, нет `init` с пробой `conversations_list`.
- [x] Qoder (#1457): `QODER_ARGS` передаётся при проверке версии, поиске моделей и продолжении сессии. Каталоги и окружение проверяет `qoder_ahap::configured_qoder_prefix` через внешний реестр (см. `docs/plans/qoder-rust-parity.md`).
- [ ] TS, оставшийся после удаления: `packages/agent-resume/src/hermes/wake.ts` (Hermes wake, отдельный пакет). Правило владельца «на TS остаются только веб-UI и bezbrowser» пока не выполнено.

- bezbrowser (bridge): lease-independent tab-scoped page-script events are supported and tested in bezbrowser 0.8.6 (#72; Herder #978/#1041). Remaining acceptance: verify that this makes Herder's per-turn lease (`page::hold`) unnecessary before changing its lifecycle; do not remove the hold based only on the bridge fixture.

### ZCode AHAP: методы, которых нет в Rust (удаление TS-адаптера, 23.12)
TS-адаптер `ZcodeAdapter` и раннер `src/ahap-zcode-runner.ts` удалены. Раннер открывал через AHAP только `init`, `createSession`, `sendMessage`, `getSession`, `getSessionMessages`, `listSessions`, `getRawTranscript`, `listProjects`, `archiveSession`, `getQueuedContinuationState`, все `controlCapabilities=false`. Методы класса ниже никому не были доступны через AHAP и удалены вместе с классом. Расширять через протокол AHAP (правило владельца: каждый метод `HarnessAdapter` доступен через AHAP), а не возвращать класс.
- [ ] Класс `ZcodeAdapter`, методы вне AHAP: `stopSession`, `detach`, `terminate`, `recover`, `forkSession`, `compactSession`, `changeModel`, `setSessionPinned`, `resumeSession`, `getParent`, `listChildren`, `findNamedSessions`, `getTranscript`, `getSessionMessagesPage`, `getFirstUserMessage`, `readModelCatalog`, `observeExistingRuntime`, `isReady`, `getSessionSnapshotReceipt`, `getActiveSessionSnapshotReceipt`, `getOfficialMeshAdmission`, `getCoordinationActiveTurnId`, `sendActiveMessage`, `getCoordinationMessageAdmission`, `getQueueProcessingState`, `resumeQueueProcessing`, `captureRetainedInput`, `canRetryRetainedInput`, `getRetainedInputAttempt`, `retryRetainedInput`, `checkpointOwnedRuntimeShutdown`, `workspaceCrashRecoveryAllowed`, `restoreParentRuntimeLoss`, `getWorkspaceCrashBoundary`, `getNativeHookTurn`, `registerNativeHookTurn`, `completeNativeHookTurn`.
- [x] Паритет по объявленному TS-раннеру (`crates/herder/tests/zcode_ts_parity.rs`): режимы доставки `queue, sync, steer`, `quotaWait`, ответы `-32602` на неверную форму отправки и создания. Закрыто в #1000. `quotaWait` вживую не проверен.
- [ ] `AHAP_ZCODE_TRANSPORT=custom-stdio` в Rust не портирован (`ahap_config.rs` отвергает); TS поддерживал его через `AHAP_ZCODE_SERVER_NODE/ENTRY`. Проверить, что прод на `official-server`.

# Каналы обновления (2026-12-24)
- `scripts/install.sh` написан на shell, хотя новый код по правилу 1 пишется на Rust: первую установку запускают там, где бинарника ещё нет. Обновление, смену канала и откат уже установленной версии можно перенести в Rust, оставив в shell только скачивание и проверку.

- Идея владельца на потом (25.12): ставить сборку до окончания полного CI. Сейчас не делаем, «слишком много проблем».
- В раздел Reliability релизов добавить очередь за общим ресурсом: сколько ждали и возобновились ли сами. Числа даст работа над общими ресурсами.

- `scripts/release_reliability.py` написан на Python рядом с остальными скриптами выпуска, но раз в час работает и на server-100. Если правило 1 («новый код на Rust») относится и к нему, перенести в Rust.

# Удаление старых имён MCP (срок 2027-01-07)

- [x] Удалены старые мультиплексные имена, разбор, тесты и legacy alias removal deadline в PR #1665 (28.12.2026). Bounded journal audit since 21.12: gptadmin-node@server-100.service и gptadmin-node@server-88.service дали 0 строк deprecated herder MCP tool; draft PR не мержить без зелёного CI.

# Живой ночной прогон через веб-интерфейс (2026-12-24)

- [ ] Ночной прогон (`crates/herder/workflows/nightly-live-path.ts`) создаёт чат ChatGPT, получает ответ, продолжает и архивирует через MCP herder. Он не открывает веб-интерфейс: увидеть тот же чат в UI под входом `agent-qa` пока никто не проверяет.

# Free limit resets (2026-12-25, docs/limit-resets.md)

- [ ] Usage lookup for MiniMax and for OmniRoute's ChatGPT accounts, so that a used-up limit spends their resets too.
- [ ] Claude: the grants come only from `/api/oauth/usage`, which answered 429 for over an hour on an account with many running CLI sessions. Find another source for them, or read them while the account is quiet.
- [ ] Claude: spending has not been seen on a real account yet (the December reset was spent by hand).
- [ ] Banked Codex resets of the ChatGPT accounts that are signed in only in the browser (maha, pro100).
- [ ] OpenCodex access tokens are read as stored; an expired one is reported as a dead sign-in although OpenCodex could renew it.
- [ ] MiniMax: renew the MiniMax Code token without a person, and check the answers on a live card.

# Обновление адаптеров без перезапуска (2026-12-25)
- [ ] `deploy/fleet/adapter_refresh.py` и `owner_list.py` написаны на Python рядом с `rollout-rust-http.py`, потому что делят с ним код. По AGENTS.md новый код должен быть на Rust: перенести вместе со скриптами выката.
- [ ] Встроенный Codex или OpenCode (URL), который не поднялся при запуске, без перезапуска не пересобирается: права на восстановление (production claim) добавляются в профиль только в памяти при старте.
