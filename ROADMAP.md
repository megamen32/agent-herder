# Roadmap

## Очередь оставшихся задач (аудит 25.12.2026)

Порядок по пользовательскому эффекту и безопасности; подробные пункты ниже остаются источником требований. Активные исполнители продолжают свою работу; эта очередь не назначает дублирующих задач.

1. **Безопасность ввода и восстановления:** неизвестный receipt принятого ask — сверять свой промпт в новом окне сообщений, не повторять неизвестный эффект; не считать оборванный поток завершённым только по событию сокета.
2. **Доступность интерфейса и доставки:** разбивать реальные `unavailable` операции веб-UI на отдельные проверяемые вертикальные срезы; проверять, что доказанный отказ до отправки не становится `outcome_unknown`; исправить несовместимый paired-выкат ChatGPT runner.
3. **Задержки и ресурсы:** остаток watchdog/read census и парковки старых чатов; чтение холодных вкладок и очистка сирот; наблюдаемость ожидания общего ресурса.
4. **Паритет и целостность:** старые unknown-черновики без текста — безопасное закрытие; оставшиеся ZCode/Hermes/Qoder AHAP-границы, разрешённые живые приёмки, внешние источники unfinished work; документированный остаток legacy TS.
5. **Операционная приёмка и отложенные решения:** установленные проверки, quota/reset-провайдеры, миграция storage при подтверждённом триггере, архитектурные рефакторинги и будущие даты. Не считать fixture/merged PR доказательством живой приёмки.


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

- Proposed (ChatGPT browser runner, rest after the 24.12 live work): (2) The stall watchdog does not read the page script's ring: a person writing into an old chat (no send of ours) or a tab appearing wakes the session only at its next `due` (at most 30 min for chats last sent to a day ago, #1026); wake it from the ring. (3) `held` (human stop) is still checked after the chat read (it needs the write gate, whose wait counts as a fail-open miss): count the gate miss separately and move the check before the read. (4) The read census (#1016) logs only reads that pass `owner_reads`; the reads of the stall watchdog and the callback scan go through the core's own AHAP adapter and are not counted there. (5) A stale uncertain draft (no chat, record unchanged for a day) answers `draft_stale` with a five minute retry (#1012/#1017); a terminal `failed` draft state would end the polling for good. (6) Read tabs (`readtab:N` in `tabs-*.json`: 9 on maha, 8 on pro100) are kept as the reading cache; a cleanup at runner start needs a rule for how long an unused one stays. (7) Our own implicit leases: the bridge hands a call without `leaseId` a lease of the caller's client id (6 h before 0.8.5, 5 min after); no runner path does that, but another client under the same id does: find who.

- Proposed: the stall watchdog's remaining reads of old chats: sessions with `continuation` on are looked at every `auto_continue::POLL` ramp, and the fail-open step resets `failures`, so a chat with no mounted tab is read again about once a minute. Park it after N misses like `park::park_until` does for sessions the watchdog can do nothing for.

- [x] Auto-continue: после явного финала («ГОТОВО», «Готово.», pull request link, см. `DONE` в `domain/auto_continue.rs`) сторож иногда шлёт ещё одно «продолжай» (живая проверка на maha-srv). Вероятная причина: слепой путь `domain/unobserved.rs::decide` (`snapshot_unobserved_continue`) не знает, что последний прочитанный ответ уже финальный, потому что решает только по `skips/status/actionable/blind_secs/continued`. Исправление: запомнить в состоянии сессии факт «последний наблюдавшийся ответ финальный» (флаг рядом с `blind_since`, файл `domain/auto_continue.rs` сейчас ровно на пределе, поэтому сначала вынести часть History в отдельный модуль), передавать его в `decide` и возвращать `Wait`; fail open: без наблюдавшегося финала поведение прежнее. TDD: интеграционный сценарий в `tests/canonical_waits/auto_continue.rs` («финальный ответ, затем слепое окно → не продолжать») и строки таблицы в `unobserved.rs`. (PR #732)
- [x] `deliver_message` в простаивающую сессию pro100-srv с новым `request_key` вернул `idempotency_conflict` (`effect unknown`, `retry forbidden`), сообщение не появилось в транскрипте (находка живой проверки Instant-кодинга). Выяснить, по чему считается конфликт (ключ по сессии, тексту или payload hash) и почему новый ключ конфликтует с чужим intent; fail open: не запрещать повтор молча, а сообщить причину и разрешить продолжить с предупреждением. TDD: интеграционный тест на границу `deliver` с двумя ключами на один payload и чистая функция решения о конфликте. (PR #736)
- [x] Восстановление неясного create теряет enrollment колбэка: create вернул `outcome_unknown`, через ~10 минут recovery подтвердил (`ack_recovered: true`), но `callback.state=unsupported reason=no_callback_route`, а при обычном успехе было `enrolled/claude_web` (сессия `60db04e0…`). В `mcp_create.rs` enrollment выполняется только на ветке `Admitted` с `recovered = false`/сохранённым sender; для восстановленного create sender берётся из attribution (`callback_target`), и при потере записи (см. #675) enrollment не создаётся. TDD: интеграционный сценарий «create unknown → recovery → enrollment сохранён» и чистая функция выбора callback target; fail open. (PR #735)
- [ ] Старые unknown-черновики ChatGPT (`chatgpt::draft…` без `remote_id` и без вкладки отправки) нечитаемы в веб-UI (`source_unavailable`, `remote_error`; #712 их не лечит, когда вкладка отправки закрыта). Привязывать по тексту первого сообщения через боковую панель/список разговоров (уникальное совпадение текста, `candidate`/`binding_candidate`), без вопроса при единственном совпадении, с вопросом при нескольких; fail open. Для привязанных сессий без смонтированной вкладки открывать `/c/<id>` в профиле инстанса (короткая аренда, чтение, закрытие): сейчас `resolve_tab` создаёт вкладку только для `Anchor/Fresh`.

- [ ] При переносе TS launcher передать в Rust launcher реальные capabilities из initialize адаптеров.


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
- **Выкат: `--chatgpt-runner` при paired-релизе.** `browser_runner_rollout.prepare` отказывает, если запуск paired (`launch['process_config']`), поэтому раннер ChatGPT нельзя обновить после перехода на paired; обновлять приходится unpaired-промоутом, а следующий paired-релиз должен брать профили из живого drop-in (раннер-выкат переписывает хэши chatgpt-профилей, и сборка paired с прежним списком падает на `public_configuration_changed`). Разрешить раннер в paired или брать профили для `dev-release build` из live автоматически. Также `dev-release build` требует, чтобы бинарники были не group-writable и `worker` в process-input совпадал с путём (`input_worker_mismatch`, `writable_by_others`): готовить через `install -m 700`.

## Backlog

**PR #474 — аварийное завершение herder-http и откат**

- [ ] Если общий лимит остановки истёк во время очистки lease, отличать аварийный выход от штатного и показывать, какие журналы остались в `PanelActive`. Проверить на нескольких привязках с зависшей очисткой одной из них.
- [ ] Обеспечить откат на бинарник до исправления: он сам не восстанавливает `PanelActive`. Перед его запуском сверить осиротевшие записи совместимой версией под эксклюзивной блокировкой и проверить переход в `Stopped`. В тесте подтвердить запуск старой версии после аварийного выхода и сохранность lease живого владельца.

- [x] Remove existing unused-code warnings in browser tab selection and workflow startup reported by `cargo check --bins`.
- [ ] **2026-12-12 Нарезка файлов больше 600 строк** (текущий лимит в `AGENTS.md`). Начинать только после завершения разбора всех открытых PR и веток, чтобы не плодить конфликты. Один файл или связка за PR, без смены поведения, поведение сначала фиксируется тестом; рутину делает исполнитель Luna/Terra. Первый кандидат: `crates/herder/src/workflows.rs`. Список кандидатов в описании PR #306.
- [ ] 2026-11-24 Двухэтапные ответы между сессиями: по умолчанию ранний реальный текст и итоговый ответ; `expect_reply=false` отключает оба и напоминания. При отсутствии итога существующий хук напоминает получателю ответить и подсказывает точный способ. Только текст assistant, с корреляцией и дедупликацией через существующие delivery/reply_to; без циклов ответа и второго планировщика. Поручение владельца 10.11.2026, план `20261107-herder-v1-core`, `SESSIONREPLIES13`.
- [ ] **2027-01-16 Связь последнего редактирования файла с сессией.** Добавить read-only просмотр того, кто последним изменил файл в рамках Agent Herder: путь, время, session/harness/host identity, change provenance и источник уверенности должны связываться с фактическим file event или commit, а не угадываться по имени агента. Предусмотреть запрос «кто последний редактировал файл?» и переход к связанной сессии/её receipt. Это будущая roadmap-задача; в текущем цикле реализация, схема хранения и runtime hooks не меняются.
# Browser tab ownership follow-up

- ChatGPT's bezbrowser transport uses the shared `crates/herder/src/adapters/browser/page.rs` connection, not the browser-chat parent sender. Apply the same remembered-tab/owner-label resolver there, including restart recovery, deterministic handling of duplicate owned tabs, and lease renewal without closing the owned tab. Preserve its existing session and target identity guarantees and add focused pure decision tests before changing the shared transport.
- After a confirmed pre-input failure, retry another eligible tab / create a new one instead of re-picking the broken one.
- Rolling back the herder binary with the same tabs.json: old version reads the new memory format as empty (back-compat: keep numeric id alongside).

# Workflow step/resume/leader follow-ups (PRs #273, #274; 2026-12-11)

- [ ] Stop должен различать «ход завершён» и «прерывание не отправлено» (`native_interrupt not_sent`) — оставшееся изменение протокола. Обработка ответа в workflow уже принимает `hold:active` + `not_attempted_no_known_handoff` и оставляет `required_or_reconcile` в `Cancelling`; это покрывают `cancellation_finishes_when_hold_preceded_every_handoff` и `cancellation_waits_when_active_turn_stop_is_unconfirmed`.
- [ ] Гонка create (`recover_only`) против cancel: in-flight create после Missing; доставлять admission или Cancel детерминированно.
- [ ] Незавершённый dispatch не должен переноситься на изменённый позиционный вызов.
- [ ] Имя шага должно быть ОДНИМ закодированным сегментом ключа (та же кодировка в rerun-фильтре).
- [ ] Явный rerun DeepSeek: новая генерация в именах сессий и delivery-ключах; уже принятые операции сохраняют старые ключи `{id}:{key}` и имя сессии без `g0`.
- [ ] `resume_intent` очищать только при сохранении следующего снапшота, а не на Running; reopen возвращает acceptance ЭТОГО плана (`workflow_run_changed` — проигравшему).
- [ ] `step()`: различать `undefined` и `null`; большой артефакт писать в новый файл, затем переключать дескриптор; список артефактов брать только из метаданных движка.
- [ ] Тесты: регрессия на limits после `globalThis.`; rerun нисходящего шага при ненулевых revisions.
- [ ] CI-флейки: recovery e2e «Codex did not reconcile the crash turn with the same owner». Сценарий ETXTBSY в unit-тесте `stalled_pipe_obeys_request_deadline_and_is_not_reused` закрыт: удерживается дескриптор записи, но запускается стабильный `/bin/sh` (`45fde4a7`; тест перенесён в `connection/tests.rs` коммитом `0b4e73c5`). Фикстура `fake_create_control` также читает сценарий через стабильный интерпретатор (`8d5a864be`). Это не подтверждает исправление recovery e2e.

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
- [ ] Ветка черновика: authority при отказе attach восстанавливается (см. выше). Не портировано: повтор того же inputId после успешной первой отправки отдаётся отказом без квитанции (TS отдаёт сохранённый результат, `ownedDraftResult`). `generation` не нужен: один процесс Writer имеет одно поколение.
- [ ] Первое сообщение нового черновика, от которого ZCode явно отказался (`failed`/`modelUnavailable`): причина видна, журнал свободен, но authority черновика не возвращается, и следующий ввод в эту же пустую сессию отклоняется. Обход: создать новую сессию. Нужна живая проверка, остаётся ли нативный черновик черновиком после отказа (#1006).
- [ ] Отправка в занятую сессию ZCode отклоняется с `activity_unknown`: адаптер не объявляет `getCoordinationActiveTurnId` (так же было в TS).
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



- Tab labels and the lanes of a runner (found 2026-12-23 on pro100): read tabs (`with_opened_tab`) and tabs opened to send into a chat nobody has open (`open_chat_tab`) are created without a route label, so a runner that dies between "open" and "close" leaves them for good; they count only toward the ceiling now. Give them a label (kind read) at creation, make the label principal the same for the main and the `-quick` lane of one profile, and let a restarted runner close its own unleased orphans. Nothing unlabeled is closed automatically.
- A create that fails before the message is sent must answer `not_submitted` with a reason, never `outcome_unknown` (pro100 at the tab limit answered `outcome_unknown` in 4-6 s). The `chatgpt rpc method=… error=…` line in native-diag shows which step it is; add a stand test at that step.

### Удаление TS-адаптеров Hermes и Qoder (23.12)
- [ ] Канарейка Hermes переведена на AHAP (`scripts/native-hermes-herder.mjs` говорит с `herder_hermes_ahap` по JSON-RPC, `native-hermes-canary.py` считает хеш бинаря). Живой прогон на сервере-44 не делался. Проверить на стенде. Отличия от TS-версии: терминальное событие `nativeType` теперь `cli-completed` (TS давал `cli-exit`), проверка транскрипта идёт через `JSON.stringify`, потому что Rust отдаёт массив строк, а не строку.
- [ ] Hermes, Rust-паритет (`docs/plans/hermes-rust-parity.md`): в job-режиме нет `getRawTranscript` (нужен буфер stdout/stderr и `redactSensitive`), нет observation-фолбэка для чужого id в `getSession`/`listSessions`/`getSessionMessages`/`getTranscript`, нет чтения HumanStop-стора, нет `pending` в `getCoordinationMessageAdmission`, нет событий gateway и MCP-уведомлений, нет `init` с пробой `conversations_list`.
- [ ] Qoder, Rust-паритет (`docs/plans/qoder-rust-parity.md`): `qoderArgs`, `cwd`, `env` из TS-конструктора не переносятся; таймаут `--list-models` 3 с вместо 2400 мс; общий `runtime::run` режет stdout на 64 КБ.
- [ ] TS, оставшийся после удаления: `packages/agent-resume/src/hermes/wake.ts` (Hermes wake, отдельный пакет) и ZCode/MiniMax. Правило владельца «на TS остаются только веб-UI и bezbrowser» пока не выполнено; ZCode и MiniMax вне этого PR.

- bezbrowser (bridge): lease-independent tab-scoped page-script events are supported and tested in bezbrowser 0.8.6 (#72; Herder #978/#1041). Remaining acceptance: verify that this makes Herder's per-turn lease (`page::hold`) unnecessary before changing its lifecycle; do not remove the hold based only on the bridge fixture.

### ZCode AHAP: методы, которых нет в Rust (удаление TS-адаптера, 23.12)
TS-адаптер `ZcodeAdapter` и раннер `src/ahap-zcode-runner.ts` удалены. Раннер открывал через AHAP только `init`, `createSession`, `sendMessage`, `getSession`, `getSessionMessages`, `listSessions`, `getRawTranscript`, `listProjects`, `archiveSession`, `getQueuedContinuationState`, все `controlCapabilities=false`. Методы класса ниже никому не были доступны через AHAP и удалены вместе с классом. Расширять через протокол AHAP (правило владельца: каждый метод `HarnessAdapter` доступен через AHAP), а не возвращать класс.
- [ ] Класс `ZcodeAdapter`, методы вне AHAP: `stopSession`, `detach`, `terminate`, `recover`, `forkSession`, `compactSession`, `changeModel`, `setSessionPinned`, `resumeSession`, `getParent`, `listChildren`, `findNamedSessions`, `getTranscript`, `getSessionMessagesPage`, `getFirstUserMessage`, `readModelCatalog`, `observeExistingRuntime`, `isReady`, `getSessionSnapshotReceipt`, `getActiveSessionSnapshotReceipt`, `getOfficialMeshAdmission`, `getCoordinationActiveTurnId`, `sendActiveMessage`, `getCoordinationMessageAdmission`, `getQueueProcessingState`, `resumeQueueProcessing`, `captureRetainedInput`, `canRetryRetainedInput`, `getRetainedInputAttempt`, `retryRetainedInput`, `checkpointOwnedRuntimeShutdown`, `workspaceCrashRecoveryAllowed`, `restoreParentRuntimeLoss`, `getWorkspaceCrashBoundary`, `getNativeHookTurn`, `registerNativeHookTurn`, `completeNativeHookTurn`.
- [ ] `renameSession` есть в интерфейсе `HarnessAdapter` (`src/types/common.ts`), но в классе `ZcodeAdapter` не реализован. Для ZCode в AHAP его нет.
- [ ] Rust уже отдаёт сверх TS: `cancelTurn`, `getMessageAdmission`, `listActiveSessions`, `getPermissionState`, `respondPermission`, `setPermissions`, `subscribeEvents`, `pollEvents`. Из перечня выше они не нужны.
- [x] Паритет по объявленному TS-раннеру (`crates/herder/tests/zcode_ts_parity.rs`): режимы доставки `queue, sync, steer`, `quotaWait`, ответы `-32602` на неверную форму отправки и создания. Закрыто в #1000. `quotaWait` вживую не проверен.
- [ ] `AHAP_ZCODE_TRANSPORT=custom-stdio` в Rust не портирован (`ahap_config.rs` отвергает); TS поддерживал его через `AHAP_ZCODE_SERVER_NODE/ENTRY`. Проверить, что прод на `official-server`.
- [ ] `tests/native/zcode_candidate_local.py` (через `candidate_release_gate`) поднимает старый TS-сервер `dist/index.js`, исходника которого (`src/index.ts`) на main уже нет: перевести гейт на Rust-кандидат или удалить вместе с `build-release-candidate.py`. `process_lease_canary.py` ждёт от профиля zcode `ahap_script`, а Rust-профиль запускает адаптер напрямую. Проба проекта (`saveProject`) уже на Python: `zcode_host_client.py`.

# ChatGPT: конец хода без текста ответа (2026-12-24)
- Если сокет страницы назвал конец хода (`turn_complete`), а поток оборван посередине, herder считает ход законченным и не перечитывает страницу (`stuck_turn::settle` смотрит только `running` и `ended_guess`). Для запроса, упавшего целиком, это уже закрыто пометкой `uncertain`.

# Каналы обновления (2026-12-24)
- `scripts/install.sh` написан на shell, хотя новый код по правилу 1 пишется на Rust: первую установку запускают там, где бинарника ещё нет. Обновление, смену канала и откат уже установленной версии можно перенести в Rust, оставив в shell только скачивание и проверку.

- Идея владельца на потом (25.12): ставить сборку до окончания полного CI. Сейчас не делаем, «слишком много проблем».
- В раздел Reliability релизов добавить очередь за общим ресурсом: сколько ждали и возобновились ли сами. Числа даст работа над общими ресурсами.

- `scripts/release_reliability.py` написан на Python рядом с остальными скриптами выпуска, но раз в час работает и на server-100. Если правило 1 («новый код на Rust») относится и к нему, перенести в Rust.

# Удаление старых имён MCP (срок 2027-01-07)

- [ ] До 07.01.2027 удалить старые мультиплексные имена (`LEGACY_TOOL_NAMES` в `crates/herder/src/mcp/catalog/flat.rs`) вместе с их разбором, тестами и `LEGACY_TOOL_NAMES_REMOVE_AFTER`. С 08.01 `scripts/check_remove_after.py` красит новые PR. Перед удалением проверить журнал: строк `deprecated herder MCP tool` с этими именами быть не должно.

# Живой ночной прогон через веб-интерфейс (2026-12-24)

- [ ] По ночам никто не проверяет живой путь через веб-интерфейс на настоящих аккаунтах: создать чат, получить ответ, продолжить, увидеть в UI. Прежняя проверка «Installed Vibe functional smoke» удалена: она была привязана к стёртому TS-релизу и падала на подготовке каждую ночь с 07.12. Стенды в CI проверяют тот же путь с поддельным ChatGPT. Вернуться после трёх настоящих задач ChatGPT подряд до PR; новую проверку писать через MCP herder.

# Free limit resets (2026-12-25, docs/limit-resets.md)

- [ ] Usage lookup for MiniMax and for OmniRoute's ChatGPT accounts, so that a used-up limit spends their resets too.
- [ ] Claude: the grants come only from `/api/oauth/usage`, which answered 429 for over an hour on an account with many running CLI sessions. Find another source for them, or read them while the account is quiet.
- [ ] Claude: spending has not been seen on a real account yet (the December reset was spent by hand).
- [ ] Banked Codex resets of the ChatGPT accounts that are signed in only in the browser (maha, pro100).
- [ ] OpenCodex access tokens are read as stored; an expired one is reported as a dead sign-in although OpenCodex could renew it.
- [ ] MiniMax: renew the MiniMax Code token without a person, and check the answers on a live card.

# Обновление адаптеров без перезапуска (2026-12-25)
- [ ] `deploy/fleet/adapter_refresh.py` и `owner_list.py` написаны на Python рядом с `rollout-rust-http.py`, потому что делят с ним код. По AGENTS.md новый код должен быть на Rust: перенести вместе со скриптами выката.
- [ ] Автопилот (`workflows/autopilot/bezbrowser.rs`) берёт профили только из аргументов запуска: новый аккаунт ChatGPT, подключённый через список, он увидит после перезапуска.
- [ ] Заголовок `x-opencode-session` принимается, только если OpenCode был среди профилей при запуске.
- [ ] Встроенный Codex или OpenCode (URL), который не поднялся при запуске, без перезапуска не пересобирается: права на восстановление (production claim) добавляются в профиль только в памяти при старте.
