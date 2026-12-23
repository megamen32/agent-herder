# Roadmap

- [ ] Web UI on Rust herder-http (#761): these UI features answer "unavailable" because no Rust backend exists yet: autopilot goal control and choice resume; auto-compact runner; session labels; single queue item read/edit; minimax herder exec policy; permission mode change and session permission state (and `permission_respond` has no core handler); codex→opencode conversion; interactive visualization graph; quota-recovery wait state; human-stop row of state separation; adapter events, enable/disable, project-launch, RAG reindex/clear. `discover_instance` attaches capabilities only on the AHAP OpenCode owner, so attach buttons stay hidden for other owners. zcode queue resume answers synchronously while the UI expects a job id. Session target to another host is declared without probing the directory.

- [ ] #504: [Move authority storage to PostgreSQL](docs/authority-storage.md) when a second writer host or sustained queue saturation justifies it. Move SQL behind domain operations before switching adapters.

- [x] #496: Persist pending limit-handoff escalation if the relay is still down at the create or callback deadline. Reconcile the human request by its original key after recovery before retrying.
- [x] #496: Extract the handoff recipe's retry, deadline and escalation decisions into pure functions with table-driven tests, keeping relay calls and clock reads at the edges. (PR #745)
- [ ] #496 follow-up: the workflow guest cannot call native code, so the limit-handoff recipe repeats the rules of `limit_handoff/decide.rs`. Add a native pure-decision effect so the recipe calls the Rust functions and the duplicate helpers go away.

- Set `AGENT_HERDER_STALL_WATCHDOG=auto` on each ChatGPT owner (maha and pro100) to discover registered sessions each tick. Only cached `running` sessions with a verified latest input qualify. Human stops and outstanding questions block recovery. Unset or `[]` disables monitoring; an explicit array limits it to the listed sessions.

- [x] ChatGPT stall watchdog: opt in through `AGENT_HERDER_STALL_WATCHDOG` on the owner, e.g. `[{"session_ref":"<registered session>","interval_secs":1800,"cooldown_secs":1800}]`. Both durations are optional; cooldown defaults to the sampling interval. Uses the existing automation tick and the mounted page cache. Only `continue` is enabled. After three attempts with no progress the next eligible sample creates a human request. Discover it with `human_request_get` using the session reference and `request_id: "pending"`; resolve using the exact returned ID.
  - Before rollback to a version without the watchdog, disable new targets and drain the current owner tick. In a read-only snapshot of the owner DB, inspect `SELECT setting_key AS session_ref,json_extract(value_json,'$.pending') AS request_key FROM settings WHERE scope LIKE '["stall",%' AND json_extract(value_json,'$.pending') IS NOT NULL`. Match each key against `settings` scope `stall:interrupt` and `intents.request_key` for that session and principal. Verify the native receipt or current input. For an acknowledged stop without confirmed continuation, or any uncertain effect, create a scoped `human_request` and record its ID with the operator before rollback. Never replay a key, clear a hold or discard the owner DB during downgrade.
- [ ] Stall watchdog follow-up: other harnesses must default to unsupported/Noop until they have individually verified passive observations and fenced interruption. Fresh-chat recovery is out of this PR: implement gate-aware `session_create` that inherits the original session's human-stop scope for both creation and first prompt; ordinary `session_create` currently checks only the global stop and treats the parent as attribution, not a fence. Account for legacy question/stop stores before enabling automatic effects.

- [x] ChatGPT auto-continue: a finished turn whose answer does not report completion gets «продолжай» on the same automation tick, without the 30-minute stall wait and without an interrupt. It needs `AGENT_HERDER_STALL_WATCHDOG` on the owner, applies to the adapters that declare `singleTurn` (ChatGPT today) and is on by default for sessions created with `on_complete=notify_parent` for a parent session. `AGENT_HERDER_CHATGPT_AUTO_CONTINUE=off` disables it, `=all` continues every registered session; `AGENT_HERDER_CHATGPT_AUTO_CONTINUE_LIMIT` caps consecutive continuations (default 20, reset by a newer human or parent input). Done means `ГОТОВО`, `Готово`, `ИТОГ`, `Итог`, `DONE`, `Done`, `COMPLETED` or `Completed` at a line start, a pull request link, or an explicit completion phrase. A person is asked through `human_request` with the last answer when the answer ends with a question that is not an offer to continue, when three answers in a row repeat the previous one, or at the limit. A human stop or an outstanding question suspends it; an empty answer is left to the parent callback.
- [ ] Child sessions follow-up (#476, review round 3): when create names a claude.ai `sender` and the caller is also a bound session, keep the bound session as `created_by_session` and the claude.ai sender as `parent_session` (today the record keeps only the sender), without the creator scan notifying the enrolled turn twice. A recovered create already honours the admitting request's `on_complete=none`; it should also take the callback target from that request rather than from the attribution an interrupted attempt stored. With `AGENT_HERDER_CHATGPT_AUTO_CONTINUE=all`, a stored claude.ai parent should not stop auto-continue when its callback was never enrolled (`on_complete=none` or a lost enrollment).
- [ ] Auto-continue follow-up: the parent callback scan still reports every finished turn to the parent within five minutes, so a parent that answers with its own «продолжай» doubles the step. Skip the callback for a turn that auto-continue took over.

- [x] ChatGPT model choice: the adapter selects any picker model before each send (decisions in `native/model_step.rs`, `model-picker.js` is DOM I/O only). Source: a session or workflow `settings.model` (forwarded only to adapters that declare `browserFeatures.modelSwitch`; other settings stay Codex-only), then the owner setting `AGENT_HERDER_CHATGPT_MODEL`, then `6.2 Sol Instant`. Empty or `current` keeps the page choice.
- [ ] ChatGPT model picker follow-ups (PR #471 review): skip the restore when the owner changed the model meanwhile; reject or report `sendMessage` `options.model` on Browser AHAP providers that cannot switch models (DeepSeek, Z.ai); pass the model on the extension `recover` path and confirm the extension build before declaring `modelSwitch`.

- [ ] ChatGPT foreign draft follow-up (#454): migrate the remaining browser draft decision/parser policy and JS tests to Rust; keep the existing browser DOM bridge limited to observation/mutation. Carry correlated recovery warnings through rejected/unknown AHAP results and receipt readback, not only successful admission. Separate confirmation of attachment loss from formatting loss; support the canonical events-only producer configuration. Make the reservation replacement retryable only with a durable pre-click refusal proof; do not silently allocate for an arbitrary missing reservation. Do not send live ChatGPT messages in acceptance tests unless separately authorized.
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

- [x] Auto-continue: после явного финала («ГОТОВО», «Готово.», pull request link, см. `DONE` в `domain/auto_continue.rs`) сторож иногда шлёт ещё одно «продолжай» (живая проверка на maha-srv). Вероятная причина: слепой путь `domain/unobserved.rs::decide` (`snapshot_unobserved_continue`) не знает, что последний прочитанный ответ уже финальный, потому что решает только по `skips/status/actionable/blind_secs/continued`. Исправление: запомнить в состоянии сессии факт «последний наблюдавшийся ответ финальный» (флаг рядом с `blind_since`, файл `domain/auto_continue.rs` сейчас ровно на пределе, поэтому сначала вынести часть History в отдельный модуль), передавать его в `decide` и возвращать `Wait`; fail open: без наблюдавшегося финала поведение прежнее. TDD: интеграционный сценарий в `tests/canonical_waits/auto_continue.rs` («финальный ответ, затем слепое окно → не продолжать») и строки таблицы в `unobserved.rs`. (PR #732)
- [x] `deliver_message` в простаивающую сессию pro100-srv с новым `request_key` вернул `idempotency_conflict` (`effect unknown`, `retry forbidden`), сообщение не появилось в транскрипте (находка живой проверки Instant-кодинга). Выяснить, по чему считается конфликт (ключ по сессии, тексту или payload hash) и почему новый ключ конфликтует с чужим intent; fail open: не запрещать повтор молча, а сообщить причину и разрешить продолжить с предупреждением. TDD: интеграционный тест на границу `deliver` с двумя ключами на один payload и чистая функция решения о конфликте. (PR #736)
- [x] Восстановление неясного create теряет enrollment колбэка: create вернул `outcome_unknown`, через ~10 минут recovery подтвердил (`ack_recovered: true`), но `callback.state=unsupported reason=no_callback_route`, а при обычном успехе было `enrolled/claude_web` (сессия `60db04e0…`). В `mcp_create.rs` enrollment выполняется только на ветке `Admitted` с `recovered = false`/сохранённым sender; для восстановленного create sender берётся из attribution (`callback_target`), и при потере записи (см. #675) enrollment не создаётся. TDD: интеграционный сценарий «create unknown → recovery → enrollment сохранён» и чистая функция выбора callback target; fail open. (PR #735)
- [ ] Старые unknown-черновики ChatGPT (`chatgpt::draft…` без `remote_id` и без вкладки отправки) нечитаемы в веб-UI (`source_unavailable`, `remote_error`; #712 их не лечит, когда вкладка отправки закрыта). Привязывать по тексту первого сообщения через боковую панель/список разговоров (уникальное совпадение текста, `candidate`/`binding_candidate`), без вопроса при единственном совпадении, с вопросом при нескольких; fail open. Для привязанных сессий без смонтированной вкладки открывать `/c/<id>` в профиле инстанса (короткая аренда, чтение, закрытие): сейчас `resolve_tab` создаёт вкладку только для `Anchor/Fresh`.

- [ ] При переносе TS launcher передать в Rust launcher реальные capabilities из initialize адаптеров.

- [ ] Review the existing npm dependency audit findings reported by `npm ci` (5 moderate, 11 high, 2 critical) and update affected dependencies after assessing impact.

- [ ] Перенести AHAP-раннеры на Rust: припаркованные изменения TypeScript не проходят архитектурный запрет на новые и увеличенные файлы в `src/`; сохранить обработку событий и отсутствие повторов мутаций.
- [ ] Перенести чтение реестра Notice Place v1 на Rust: листинг в `src/automation/v1-noticeplace-runtime.ts` увеличен (+16 строк, `f7b29c3d`) для постраничного чтения и не проходит архитектурный запрет на рост `.ts` в `src/`; сохранить отказ при неполном списке, единственную точную привязку сессии и только читающие вызовы.
- [ ] Подключить quota/models caps к launcher при переносе TS launcher: передавать снимок capabilities из initialize адаптера; необъявленные возможности остаются выключенными.

- [ ] **Установить семантический автопилот Codex после автопродолжателя и проверить его на рабочем сервере.**
  - [x] Rust восстанавливает прерванный ход Codex на сохранённой модели. Стенды Codex и OpenCode сверяют нативную квитанцию, проверяют разрешённый запасной маршрут и отсутствие повторной отправки после перезапуска. [Codex](tests/native/codex_recovery_stand.py) · [OpenCode](tests/native/opencode_recovery_stand.py)
  - [x] Судья получает поручение, уточнения человека и последний завершённый ответ явно включённого чата. На стенде пропущенный пункт привёл к одному продолжению. На полный ответ судья вернул `done`, после перезапуска число отправок сохранилось. Проверены ручная остановка, ожидание решения человека, активная цель Codex и потеря подтверждения. [Правило Rust](crates/herder/SESSION_AUTOPILOT.md) · [Нативный стенд](tests/native/codex_autopilot_stand.py)
  - [x] Установщик принимает профиль судьи при действующем восстановлении. При совместном обновлении он проверяет область автовозобновления и совпадение реестров ручных остановок. [Тест установки](deploy/fleet/process-leases-adapters-test.py)
  - [ ] Проверить на установленной версии, что инспектор и `/autopilot on|status|off` управляют одним правилом через действующий Rust-процесс. Выбор чата должен сохраняться при перезапуске. Режим `self` и полные цели продолжают обслуживаться их текущим исполнителем. [Проверка команд](tests/autopilot-plugin-stand.py)
  - [ ] Получить в тестовом чате квитанцию продолжения от установленного Herder со штатным судьёй. В проверке 21 ноября судья вернул HTTP 429 с кодом 1113, квота Z.AI исчерпана. В тестовом чате было ноль автоматических отправок. Проверка повторного запуска после сбоя Codex работает независимо от доступности судьи.

- [x] Context-mode-backed transcript retrieval — completed 2026-07-30; Agent Herder now uses bounded Context Mode-style local ranking for `query` or lead `need`.
- [x] Workspace-scoped canonical transcript archive — completed 2026-07-30; raw-source archive, CWD isolation, retention, and navigation are available.
- [x] Simplify transcript access to raw export plus permanent navigation card — completed 2026-07-30; `export_transcript` supersedes internal context ranking and transcript search.
- [ ] Event-driven ChatGPT `E-Frontier` secretary loop — proposed 2026-08-10; Telegram DM/group inbound event -> durable dedupe/wake -> authenticated Mac mini browser worker -> ChatGPT session continuation. Plan selection and browser/source gates pending.
- [ ] quota-lens forecast v2 — proposed 2026-09-06; user request: more realistic ETA than gaussian point estimate. Tier 1 (do when quota history ≥ 3 days): interval forecast instead of point (median + 80% band from pairwise rate spread), robust burn-rate (Theil–Sen or trimmed mean) instead of gaussian mean, hour-of-day burn-risk heatmap from accumulated history. Tier 2 (only after 2–3 weeks of data): empirical-Bayes hourly rate priors (Gamma, shrinkage to global mean) → posterior ETA distribution; day-of-week factor only if variance decomposition shows effect. Rejected for now as premature: full MCMC/Kalman/ML.
- **Выкат: `--chatgpt-runner` при paired-релизе.** `browser_runner_rollout.prepare` отказывает, если запуск paired (`launch['process_config']`), поэтому раннер ChatGPT нельзя обновить после перехода на paired; обновлять приходится unpaired-промоутом, а следующий paired-релиз должен брать профили из живого drop-in (раннер-выкат переписывает хэши chatgpt-профилей, и сборка paired с прежним списком падает на `public_configuration_changed`). Разрешить раннер в paired или брать профили для `dev-release build` из live автоматически. Также `dev-release build` требует, чтобы бинарники были не group-writable и `worker` в process-input совпадал с путём (`input_worker_mismatch`, `writable_by_others`): готовить через `install -m 700`. Состояние outbox в `state.db` нельзя править внешним sqlite (триггер `herder_writer_version`): нужна служебная операция закрытия устаревших записей в самом herder.

## Backlog

**PR #474 — аварийное завершение herder-http и откат**

- [ ] Если общий лимит остановки истёк во время очистки lease, отличать аварийный выход от штатного и показывать, какие журналы остались в `PanelActive`. Проверить на нескольких привязках с зависшей очисткой одной из них.
- [ ] Обеспечить откат на бинарник до исправления: он сам не восстанавливает `PanelActive`. Перед его запуском сверить осиротевшие записи совместимой версией под эксклюзивной блокировкой и проверить переход в `Stopped`. В тесте подтвердить запуск старой версии после аварийного выхода и сохранность lease живого владельца.
- [ ] Review the existing dependency vulnerabilities reported by `npm ci` (5 moderate, 11 high, 2 critical); assess applicability before updating dependencies.

- [x] Remove existing unused-code warnings in browser tab selection and workflow startup reported by `cargo check --bins`.
- [ ] Review npm audit findings reported by `npm ci`: 18 vulnerabilities, including 11 high and 2 critical; assess applicability and update affected dependencies separately.
- [ ] **2026-12-12 Нарезка файлов больше 800 строк** (правило размера файла в `AGENTS.md`, мягкий лимит 600, жёсткий 800). Начинать только после завершения разбора всех открытых PR и веток, чтобы не плодить конфликты. Один файл или связка за PR, без смены поведения, поведение сначала фиксируется тестом; рутину делает исполнитель Luna/Terra. Первый кандидат: `crates/herder/src/workflows.rs`. Список кандидатов в описании PR #306. CI-чек на размер не вводим, пока долг не разобран.
- [ ] 2026-11-24 Двухэтапные ответы между сессиями: по умолчанию ранний реальный текст и итоговый ответ; `expect_reply=false` отключает оба и напоминания. При отсутствии итога существующий хук напоминает получателю ответить и подсказывает точный способ. Только текст assistant, с корреляцией и дедупликацией через существующие delivery/reply_to; без циклов ответа и второго планировщика. Поручение владельца 10.11.2026, план `20261107-herder-v1-core`, `SESSIONREPLIES13`.
- [ ] **2027-01-16 Связь последнего редактирования файла с сессией.** Добавить read-only просмотр того, кто последним изменил файл в рамках Agent Herder: путь, время, session/harness/host identity, change provenance и источник уверенности должны связываться с фактическим file event или commit, а не угадываться по имени агента. Предусмотреть запрос «кто последний редактировал файл?» и переход к связанной сессии/её receipt. Это будущая roadmap-задача; в текущем цикле реализация, схема хранения и runtime hooks не меняются.
# Browser tab ownership follow-up

- ChatGPT's bezbrowser transport uses the shared `crates/herder/src/adapters/browser/page.rs` connection, not the browser-chat parent sender. Apply the same remembered-tab/owner-label resolver there, including restart recovery, deterministic handling of duplicate owned tabs, and lease renewal without closing the owned tab. Preserve its existing session and target identity guarantees and add focused pure decision tests before changing the shared transport.
- Browser-chat parent currently renews its six-hour lease only when sending. Add a lifecycle-managed heartbeat every two hours so an idle sender retains ownership.
- After a confirmed pre-input failure, retry another eligible tab / create a new one instead of re-picking the broken one.
- Rolling back the herder binary with the same tabs.json: old version reads the new memory format as empty (back-compat: keep numeric id alongside).

# Workflow step/resume/leader follow-ups (PRs #273, #274; 2026-12-11)

- [ ] Stop должен различать «ход завершён» и «прерывание не отправлено» (`native_interrupt not_sent`) — оставшееся изменение протокола. Обработка ответа в workflow уже принимает `hold:active` + `not_attempted_no_known_handoff` и оставляет `required_or_reconcile` в `Cancelling`; это покрывают `cancellation_finishes_when_hold_preceded_every_handoff` и `cancellation_waits_when_active_turn_stop_is_unconfirmed`.
- [ ] Гонка create (`recover_only`) против cancel: in-flight create после Missing; доставлять admission или Cancel детерминированно.
- [ ] Resume отменённого DeepSeek-рана: сохранять и сверять Started-dispatch, включая keys, по которым нет результата в журнале.
- [ ] Незавершённый dispatch не должен переноситься на изменённый позиционный вызов; Latest должен сравнивать скомпилированный источник со `snapshot["source"]`, а не всегда ставить `source_changed=true`.
- [ ] Имя шага должно быть ОДНИМ закодированным сегментом ключа (та же кодировка в rerun-фильтре); именованный колбэк, переданный в `step()`, проверять через TS checker.
- [ ] Явный rerun DeepSeek: новая генерация в именах сессий и delivery-ключах; уже принятые операции сохраняют старые ключи `{id}:{key}` и имя сессии без `g0`.
- [ ] `resume_intent` очищать только при сохранении следующего снапшота, а не на Running; reopen возвращает acceptance ЭТОГО плана (`workflow_run_changed` — проигравшему).
- [ ] `step()`: различать `undefined` и `null`; большой артефакт писать в новый файл, затем переключать дескриптор; список артефактов брать только из метаданных движка.
- [ ] Тесты: регрессия на limits после `globalThis.`; rerun нисходящего шага при ненулевых revisions.
- [ ] CI-флейки: recovery e2e «Codex did not reconcile the crash turn with the same owner»; ETXTBSY в тестах codex fake-binary.

Из плана [`docs/plans/workflow-step-resume-leader.md`](docs/plans/workflow-step-resume-leader.md) ещё не сделаны: PR C (leader) и PR D (`ask<T>`, named agents, `run()`, example, deploy).

# ChatGPT answer-ready follow-ups (PR #284; 2026-12-12)

- Явный `shutdown` ждёт активного observer и, при неопределённом результате, дополнительную сверку с bezbrowser без общего бюджета закрытия: медленный, но отвечающий bezbrowser может задержать ответ дольше 10 секунд. Ограничить ожидание общим бюджетом, чтобы вызывающий получал `Unavailable` и мог повторить shutdown. Замечание CodeRabbit по a2431ed.
- Живая проверка: после деплоя herder проверить событие `answer-ready` на настоящем ответе ChatGPT во вкладке herder в Profile 4 (userScripts: available) и записать результат.

# ChatGPT browser harness: остаток после стабилизации maha/pro100 (2026-12-20)

Сделано (PR #753–#828): create/привязка (текст, MAIN-событие), параллельные create без очереди, чтения несмонтированных чатов через читающую вкладку (одна на профиль, закрытие при простое), пауза профиля по 429 с коротким стартом от `Retry-After`, интервал 15 с между сетевыми чтениями, `turn` (running/ended) из потока страницы в статусе сторожа, диагностика `cooldown armed via=…`.

- [x] Dots: Dot — сессия `dot_<prefix>_<id>` (страница `/dots/<prefix>~<id>`, prefix — UUID или 64 hex), в списке первой (`/backend-api/tbo`, раз в 10 мин на вкладку), чтение комнаты `messaging/rooms/<id>/messages` через гейт 429 (при кулдауне — строки открытой страницы), отправка в странице Dot с квитанцией по новой своей строке; фейковый Dot в CI (`tests/native/dots_smoke.py`). Тесты только на pro100 (комната одна на аккаунт).
- [ ] Dots, остаток: вложения в Dot; занятость Dot (сейчас всегда idle); комната отдаёт только последние 10 сообщений — догружать по `prev_cursor`; заголовок сессии «Dot» вместо id.
- [ ] Старые черновики со статусом unknown: привязка по тексту (#793/#794) покрывает новые; старые записи без текста остаются без привязки — закрыть вручную или добавить разовый reconcile.
- [ ] Уникальные маркеры в промптах create (сейчас привязка по тексту первого сообщения; одинаковые тексты двух create различает только порядок событий).
- [ ] Автопилот (herder-http, passive read): читать холодные чаты по одному и не чаще, чем раз в 15 с на профиль (межпроцессный интервал уже есть); использовать `turn` вместо угадывания по DOM.
- [ ] Читающая вкладка: при полном профиле читать в одной из своих «Read»-вкладок без draft-маркера, а не ждать eviction; чистка вкладок-сирот после рестарта раннера (с #821 помечаются `readtab:<id>`).
- [x] Красные тесты на main (2026-12-20): `owner_disarm*` (#824, umask) и `adapter_lease` crash (#830) исправлены; случайные падения на 104 потоках (`codex::…::turns`, `process_resources::declarations_are_advisory…`, `automation_jobs` reopen, `enroll` lock_bounded) — одна причина: `flock` держит копия дескриптора у форкнутого, ещё не exec-нувшего потомка другого потока. Общий `application::lock_blip::try_lock` (ограниченное ожидание; настоящий держатель всё равно получает `WouldBlock`) подключён в этих местах; полный `cargo test --lib` на 104 потоках 10 из 11 раз зелёный. Остальные `try_lock` этого же вида (автопилотные/ownership) переводить на хелпер по мере появления флаков.

## Остатки ревью #248/#275
Пункты ниже остались после проверки замечаний PR #248 и #275 по текущему коду. Ссылки ведут к исходным ревью; причины сохранения указаны у каждого пункта.

### PR #248 — workflow management UI/runtime

### PR #275 — session search
- **Известный bounded-риск вне найденных unresolved threads:** в `PhaseRunner.stop_child` (`run_phase.py`) проверять завершение всей группы процессов, а не считать завершение родителя завершением группы; исходный review thread для этого пункта не найден. Оставлено: `run_phase.py` и `PhaseRunner` отсутствуют в текущем дереве репозитория, поэтому их потребитель и место исправления не подтверждены.
- **Не сохранять текст наблюдения без разрешённого экспорта:** для новых status/observation текст больше не индексируется, а явный export индексируется после успешного archive. Оставлено: политика и безопасное удаление уже сохранённых наблюдений требуют отдельной миграции с различением происхождения записей, которого существующая схема не хранит. [Aggregate review #275](https://github.com/megamen32/agent-herder/pull/275#pullrequestreview-6314529301)

## Остатки ревью #521 (аренда: кто держит)
- **Осиротевший держатель релиз-моста:** записи моста не несут pid, поэтому очередь не освобождает их по мёртвому процессу (каноническая аренда переживает процесс). Нужно освобождать точный осиротевший claim с проверкой execution binding и execution lock, затем очередь. Исходный тред: [#521](https://github.com/megamen32/agent-herder/pull/521).
- **Текст цели для релиз-моста:** `purpose` сейчас передаётся только через `resource_acquire` (`info`); TS-клиент релиза его не отправляет.
- **Освобождение по queue_id:** `lease_release` освобождает по session_id; привязать к queue_id, проверенному под той же блокировкой.

## Разбиение файлов (file-split)
- **message_index: решение о нумерации при записи:** `observe_messages_locked` (`application/scoped_stop/message_index/observe_locked.rs`) смешивает выбор номеров и вставку в БД; вынести решение в чистую функцию с таблицей тестов, поведение не менять.
- **messages: upsert_observation_impl:** `search/messages/upsert.rs` (около 150 строк) смешивает решение о сохранении строк (legacy, finality, positions) и SQL; вынести решение в чистую функцию с таблицей тестов, поведение не менять.

## Разбиение файлов: остаток смешанной логики
- **`owner_reads/handle_read.rs` (`handle`, ~570 строк):** решения доступа, поиска и индексации смешаны с I/O в одной функции. Вынесено без переписывания (только перенос); выделить чистые решения за прежним интерфейсом отдельным PR, зафиксировав поведение тестом.

## Разбиение файлов: остаток смешанной логики (codex control)
- **`CodexControl::lookup_request` (`adapters/codex/control/lookup.rs`):** пагинация и классификация поиска смешаны с RPC-вызовами; вынести решение о следующем шаге в чистую функцию с таблицей тестов, поведение не менять.
- **`browser_chat_parent/open_flow.rs`:** открытие вкладки и отправка смешивают решения (какую вкладку взять, нужен ли повтор) с вызовами `BrowserMcp::call`. Перенесено без переписывания; выделить решение в чистую функцию с таблицей тестов отдельным PR.

## Разбиение файлов: остаток смешанной логики (owner_launch)
- **`owner_launch/app.rs` (`OwnerApp::call`, ~550 строк):** маршрутизация MCP-вызовов смешана с I/O и решениями доступа в одной `call`. Перенесено без переписывания (585 строк, в пределе 600); выделить чистые решения маршрута за прежним интерфейсом отдельным PR, зафиксировав поведение тестом.

## Разбиение файлов: остаток смешанной логики (project_release_bridge)
- **`project_release_bridge/bridge_status.rs` (`acquire`, ~160 строк) и `Bridge::handle`/`guard_request`:** решения очереди, занятости и повтора смешаны с чтением и записью файлов ledger. Перенесено без переписывания; вынести решения в чистые функции с таблицей тестов отдельным PR, поведение не менять.

## Разбиение файлов: остаток смешанной логики (process/storage)
- **`storage/store_prepare.rs` (`prepare_locked`, ~80 строк) и `storage/store_launch.rs` (`try_cancel_unlaunched`, `launch_worker`):** решения о допуске, отмене без эффектов и выборе пути запуска смешаны с файловыми записями и порождением процесса. Перенесено без переписывания; вынести решения в чистые функции с таблицей тестов отдельным PR, поведение не менять.

## Разбиение файлов: остаток смешанной логики (owner_multi)
- **`owner_multi.rs` (`MultiOwner::route_call`):** корень сведён к 127 строкам. Выбор ветки и владельца вынесен в чистые функции `owner_multi/route_decide.rs` (таблица в `route_decide_tests.rs`), сборка ответов и слияние строк списков в `owner_multi/route_assemble.rs` (тесты в `route_assemble_tests.rs`). Эффекты в `route_effects.rs` и `route_listing.rs`. Осталось смешанным и не вынесено без риска смены поведения: (1) `route_listing.rs::fanout`: чтение владельцев, постраничные вызовы и `registry_cleanup::maintain` чередуются с ранними возвратами по ошибкам источников; (2) `chat_registry::project` пишет архив дублей в БД внутри сборки списка; (3) `route_effects.rs::await_workflow`: дедлайн и ветка отмены зависят от часов и `ctx.ct`; (4) выбор владельца по ACL (`owner_reads::authorize_reference`, `by_session`, `resolve_native`) читает базу на каждом шаге, поэтому решения принимаются по результатам чтения, а не до него.

## Разбиение файлов: остаток смешанной логики (mcp_create)
- **`scoped_stop/mcp_create/port.rs` (`ApplicationPort::call`, ~540 строк):** одна async-функция смешивает разбор запроса, решения о допуске, отмене без эффектов и выбор пути (именованный create, очередь, синхронный путь) с записью в БД и вызовами создания. Перенесено без переписывания, в пределе 600 строк; выделить решения в чистые функции с таблицей тестов отдельным PR, поведение не менять.

## Разбиение файлов: остаток смешанной логики (scoped_profile)
- **`bin/herder_native_stdio/scoped_profile/launch.rs` (`open_bound_owner`, `open_profile`):** чтение окружения (`CODEX_THREAD_ID`, `HERDER_OWNER_REQUEST_LIMIT`) и файлов (профиль, SQLite) смешаны с решениями о допуске и привязке владельца. Перенесено без переписывания (369 строк); вынести решения в чистые функции с таблицей тестов отдельным PR, поведение не менять.

# Остатки ревью PR #493 (квоты по аккаунтам; 2026-12-18)

- [ ] Аккаунт с `credits_exhausted`/`insufficient_balance` не должен попадать в `best_backend_id` и в сводку, но его свежие процентные окна сохранять; `insufficient_balance` не затирать значением `auth` при недоступном live-чтении.
- [ ] `best_backend_id`: исключать аккаунт, если исчерпано ЛЮБОЕ его окно, а не только выбираемое.
- [ ] Таймаут второго endpoint (`/credits`) не должен отбрасывать уже полученный ответ `/key`.
- [ ] `router_quota.rs`: брать `now` после live-запроса (свежесть кэша и сброс окна).
- [ ] `docs/rust-quota.md`: уточнить гарантию частичной инвентаризации OpenCodex (`inventory_too_large` без `inventory_partial`).
- [ ] OpenCodex остаётся `stale` из-за `hub_relay_credential_unavailable` (herder не получает relay-доступ); неактуально, пока лимиты opencodex недоступны.
- [ ] Автопилот: роли аккаунта (`session:…` у summarizer и leader) не переводятся в id чатов в `tick_edge.rs` (у `WorkflowApplication` нет доступа к `SessionRegistry`), поэтому защита «чат — служебная роль» неактивна; сейчас это видно предупреждением `role session(s) not resolved` в каждом ответе тика. Нужно передать путь к хранилищу сессий в `WorkflowApplication` и подставить `resolve` вместо `[None, None]`.

# ZCode AHAP: остатки PR-F (Writer в бинаре `herder_zcode_ahap`)

- [x] Стоп-удержание (human stop) подключено к бинарю через файл TS-стора (`AGENT_HERDER_HUMAN_STOP_STORE` или `~/.local/state/agent-herder/human-stops.json`), а не через ScopedAuthority. Чистый разбор `zcode/human_stop.rs` повторяет `parseHumanStopFile` и `isHeld`: весь файл строго валиден, первая запись `(harness, id)` решает. Файл читается на каждую проверку, без кэша. Нет файла: не удержана. Повреждённый или нечитаемый файл: отказ в отправке с причиной (как TS, который бросает ошибку). Для `queue`, `steer` и sync удержание проверяется до любого native-чтения. Интеграционный тест `zcode_ahap_writer_stdio` на собранном бинаре с фейковым сервером ZCode: удержанная сессия не открывает native, свободная доходит до WebSocket. Отличие от TS: `Date.parse` в TS мягче, Rust принимает только RFC 3339 (лишние отказы, не пропуски стопа). Вопрос к владельцу: AGENTS.md велит fail open при неизвестном состоянии, а здесь отказ сделан намеренно по заданию (стоп важнее доставки); решение нужно подтвердить.
- [x] `AGENT_HERDER_HUMAN_STOP_STORE` добавлен в унаследованные переменные раннера (`adapters/ahap/env.rs`). Раннер стартует с `env_clear`, без этого путь стора с herder-сервиса не доходил бы до `herder_zcode_ahap`, и стоп читался бы из пути по умолчанию.
- [x] `AHAP_ZCODE_CREATE_MODEL` больше не отключает запись: pin проверяется по нативному каталогу (`model-selection.getView`) до `createSession` и добавляется в аргументы с уровнем рассуждения (`create_model::with_pin`). Не проверено на живом сервере.
- [ ] Вложения (`options.images`) не доходят до envelope Writer: `queue/delivery.rs` не расширяется, `send_attachments::with_attachments` ждёт вызова в точке envelope. Пока запрос с картинками отклоняется явно.
- [x] Sync-путь (`queue: false`) идёт через fenced `Store::send`: pending/Draining/стейл-журнал блокируют отправку, запись остаётся для `getMessageAdmission`. Неоднозначный исход (timeout, потеря сокета, ack другой сессии) остаётся pending и сверяется, не повторяется. Сверка `getMessageAdmission` снимает pending только при доказанном admission (native events); отсутствие доказательств оставляет pending, журнал тогда занят до ручной сверки.
- [ ] Sync-путь не ждёт старта хода (`waitForTurnStart`, TS `zcode.ts` 2620-2647) и не возвращает `nativeInputMessageId`.
- [ ] Драфт-authority в `queue/delivery.rs` (`invoke`) удаляется до успешного `Subscription::attach`. Отказ attach до native send теряет draft, повтор приходит без proof. Нужно восстанавливать authority при доказанном отказе; `Subscription::attach` забирает соединение, поэтому правка требует возврата соединения из attach. Файл на 591 строке, лимит 600.
- [ ] Наблюдение падения супервизора (`Writer.crash`) и `workspaceCrashBoundary` не подключены: `crash` всегда пусто.
- [x] Супервизор должен задавать `AHAP_ZCODE_STATE_DIR` и `AHAP_ZCODE_LEASE_GENERATION` для своего поколения (PR-I). Без них процесс отдаёт только чтение. Сейчас никто их не задаёт: `herder-http` (`production.rs`, `adapter_profile.rs`) стартует журнал Rust-владельцем, но дочерний AHAP запускается через `external_registry::Candidate` со статическим окружением (`env_clear`, registry entry), где поколения нет. Статическое значение поколения не подходит: после следующего старта оно расходится с журналом и запись молча закрыта. Нужно решение архитектуры: (а) передавать поколение и каталог при каждом старте через spawn-замыкание `Store::start`, (б) отдельный поставщик окружения на поколение. Allowlist в `bindings.rs` без этого не меняется. Решение: владелец на каждом старте проходит `application/adapter_lease/claim.rs` (чистый план, блокировка `<resource>.writer.lock` передаётся раннеру и живёт, пока жив раннер) и передаёт поколение и каталог через `AHAP_ZCODE_*`; при отказе раннер только читает, причина в stderr владельца. Декларация `lease_writer` в профиле адаптера, форма без `ahap_script` для Rust-бинаря.
- [x] Smoke без нативного сервера: отказ записи при владельце журнала не Rust; удержанная сессия отказана до native, свободная доходит до авторизованного WebSocket фейкового сервера (`tests/zcode_ahap_writer_stdio.rs`). Фейк не шлёт host hello, поэтому отправка до ответа не доходит. Живой путь `sendMessage` на dev-инстансе не проверен.
- [ ] Живая приёмка не пройдена: follow-up PR (review-fixes для #855, #862, #864) проверен юнит-тестами и `cargo check --bins`, но не на dev-инстансе ZCode. Приёмка выполняется отдельно через тред выкатки. Не объявлять ZCode writer готовым до неё.
- [x] Follow-up ревью #855/#862/#864: буферизация кадров слушателей во время RPC (`connection/frames.rs`), регистрация новых сессий до native-отправки (`Registrar`, дедуп по id), повторная проверка gate после resume в `send_sync`, пустой `images: []` нормализуется, `AHAP_ZCODE_CREATE_MODEL` и не-каталог `state_dir` отключают запись. Решения вынесены в чистые функции `write_route::plan` и `write_route::settle`.

# ZCode AHAP: остатки PR-G (холодный handoff `sendHerderQueuedMessage`)

Покрыто: чистые решения в `cold_send.rs` (допуск запроса, стоп-удержание, idle-проба, prepared-доказательство, `after_send`), план порядка доказательств и формы квитанций в `cold_handoff/plan.rs`, эффект-край `cold_handoff.rs::prepare` (preflight, live-проба, стоп, `QueueSubscription::open` как граница, два post-boundary доказательства с `fresh_queue` между ними), `cold_read::read_live` и `QueueSubscription::{open_cold, queue_json, fresh_queue}`. `open_cold` подписывается без предварительного чтения загруженного рантайма, как TS `openOwnedQueueSubscription`. Внутри lease отправки нет: `prepare` возвращает `Prepared` с открытой подпиской.

- [ ] Отправка внутри lease не подключена. Нужно выполнить Writer-путь (`queue/delivery.rs` `mutate`) на подписке из `Prepared`, затем `cold_send::after_send` и закрыть lease на всех путях. `delivery.rs` 592 строки и не расширяется: нужен отдельный небольшой модуль, который принимает подписку и вызывает уже существующую точку. До этого `prepare` не вызывается ни одним маршрутом.
- [ ] Маршрут `sendMessage` для холодных сессий (`queue: true`, без steer) не переключён на handoff. Это зависит от пункта про стоп-удержание ниже: без источника удержания запись в бинаре выключена, и маршрут не меняется.
- [ ] Ветка черновика (`sendOwnedDraftInitialInput`, `ownedDrafts`, `firstInputId`, `generation`) не портирована. Покрыта только холодная ветка `prepareZcodeContinuationSubscription`.
- [ ] Живая проверка `prepare` на dev-инстансе не выполнена. Юнит-тестов на край нет (нужен настоящий WebSocket-сервер ZCode); покрыты решения `plan.rs`, `cold_send.rs`, `queue_json` и `snapshot_json`.

### Tab capacity vs the autopilot (22.12)
- ChatGPT profile tab limit is 12 (was 8): at eight, a chat created for the autopilot lost its tab to capacity eviction before the autopilot's one-chat-per-sweep read reached it (maha -8, `tab-capacity.log` 06:12:45Z `close … (Unread)`).
- Done (22.12): the autopilot publishes the chats it still works through (open run, queued start or run state) as a pin set per browser in the shared runtime directory (`adapters/browser/tab_pins.rs`, ten-minute deadline, refreshed every tick); capacity eviction never closes a pinned tab and asks the owner when only pinned tabs remain.
- Proposed (B): discovery reads a bound chat that has no tab through a short-lived read tab (as the ask does), not only the chats open in the profile; needed after a browser restart, which loses every tab. Watch the 429 budget (`read_gap`).

### Экран «начато, но не закончено» (22.12)
- [ ] Источники незавершённой работы (`crates/herder/src/adapters/unfinished/`) читают файлы харнессов напрямую. Внешний адаптер отдать свои цели и дела пока не может: нужен метод в AHAP.
- [ ] Цели Claude Code снаружи не видны, Hermes, Qoder и MiniMax не подключены. Дела проекта из OpenChamber (`context.json`) на экран не выводятся.
- [ ] Экран видит хранилища только той машины, где работает herder-http.

### Ask: промпт с неизвестным исходом (23.12)
- Сейчас при неизвестном исходе отправки (receipt не пришёл) ask по idle timeout завершается ошибкой «not sent again». Следующий шаг: перечитать чат и найти свой промпт по тексту только среди сообщений ПОСЛЕ baseline этого ask (одинаковые «продолжай» в чате есть); нашли → дочитать ответ; не удалось прочитать → ждать или ошибка; повторная отправка только при доказанном отсутствии промпта.
- Следом: ask по принятому промпту без явного end-of-turn завершается по стабильности чата; при появлении перехвата (A) заменить стабильность признаком done/conversation-turn-complete.
- Очередь записи SQLite при медленном диске: watchdog.rs:327 занимал очередь записи (за минуту 64 захвата, 56 с суммарно вместо 3–5; queue_timeout до 20 с; session_create получал create_queue_unavailable). Писать только при изменении или пачкой, не держать запись во время чтения, создание сессий выше watchdog; начать с падающего теста с искусственно медленной записью.

### Изоляция теста role_chats (23.12)
- `workflows::autopilot::role_chats::tests::autopilot_role_chats_sent_draft_route_is_the_chat_the_autopilot_holds` стабильно красный локально в рабочих деревьях на server-100 (route_of_draft возвращает None), в CI зелёный. Вероятно зависит от окружения разработчика (HOME / каталоги draft-хранилища). Воспроизвести, изолировать tempdir-ом.


- Tab labels and the lanes of a runner (found 2026-12-23 on pro100): read tabs (`with_opened_tab`) and tabs opened to send into a chat nobody has open (`open_chat_tab`) are created without a route label, so a runner that dies between "open" and "close" leaves them for good; they count only toward the ceiling now. Give them a label (kind read) at creation, make the label principal the same for the main and the `-quick` lane of one profile, and let a restarted runner close its own unleased orphans. Nothing unlabeled is closed automatically.
- A create that fails before the message is sent must answer `not_submitted` with a reason, never `outcome_unknown` (pro100 at the tab limit answered `outcome_unknown` in 4-6 s). The `chatgpt rpc method=… error=…` line in native-diag shows which step it is; add a stand test at that step.

### Удаление TS-адаптеров Hermes и Qoder (23.12)
- [ ] Канарейка Hermes переведена на AHAP (`scripts/native-hermes-herder.mjs` говорит с `herder_hermes_ahap` по JSON-RPC, `native-hermes-canary.py` считает хеш бинаря). Живой прогон на сервере-44 не делался. Проверить на стенде. Отличия от TS-версии: терминальное событие `nativeType` теперь `cli-completed` (TS давал `cli-exit`), проверка транскрипта идёт через `JSON.stringify`, потому что Rust отдаёт массив строк, а не строку.
- [ ] Hermes, Rust-паритет (`docs/plans/hermes-rust-parity.md`): в job-режиме нет `getRawTranscript` (нужен буфер stdout/stderr и `redactSensitive`), нет observation-фолбэка для чужого id в `getSession`/`listSessions`/`getSessionMessages`/`getTranscript`, нет чтения HumanStop-стора, нет `pending` в `getCoordinationMessageAdmission`, нет событий gateway и MCP-уведомлений, нет `init` с пробой `conversations_list`.
- [ ] Qoder, Rust-паритет (`docs/plans/qoder-rust-parity.md`): `qoderArgs`, `cwd`, `env` из TS-конструктора не переносятся; таймаут `--list-models` 3 с вместо 2400 мс; общий `runtime::run` режет stdout на 64 КБ.
- [ ] Qoder: правило фильтра `--list-models` (строки `Model`, `----`, `error reading model list`) раньше проверял TS-тест `tests/model-catalog-parsers.test.ts`, который удалён вместе с парсером. Добавить Rust-тест на `qoder_port::models`.
- [ ] TS, оставшийся после удаления: `packages/agent-resume/src/hermes/wake.ts` (Hermes wake, отдельный пакет) и ZCode/MiniMax. Правило владельца «на TS остаются только веб-UI и bezbrowser» пока не выполнено; ZCode и MiniMax вне этого PR.
