# Roadmap

## Active P0 — Agent Herder: unified process leases and native resume (handoff 2026-11-15)

- [ ] **Закончить внедрение единого Herder (`resource` + `automation`), без standalone Agent Resume scheduler.** Автопродление lease вне LLM, durable process receipt и ровно одно возобновление исходной сессии. **Полный handoff:** [`docs/implementation/process-leases-handoff-20261115.md`](docs/implementation/process-leases-handoff-20261115.md). [Архитектурный план](https://chatgpt.com/space/page_835ee164266081918e5e4297ac92a2a3).
- [x] **Основа внедрена:** canonical resource ledger v2 (27 ресурсов / 28 mappings), миграция шести authority, сохранение UNKNOWN/трёх чужих holds; OpenCode process→renew→single wake E2E — PASS.
- [ ] **P0 / Reconcile & ZCode:** заново сопоставить live TS/native SHA, `main`, PID и claims (срез 15.11 ~04:30 уже может устареть). Проверить оригинальную задачу `a0ede4a0a45666d18b4d23353ade599d` без replay; затем доказать **один** ZCode native wake/input/assistant turn и idle.
- [ ] **P0 / Rollout & acceptance:** при необходимости парно обновить TS+Rust под новым release claim (не fence 122); проверить Codex, поддерживаемые OpenCode, ZCode, ChatGPT/browser и Hermes по реальному native admission; исключить второй scheduler. Зафиксировать production receipts, commit/push и release cleanup.
- **DoD:** работающий production Herder, единая authority, E2E каждого фактически поддерживаемого harness, no duplicate spawn/wake и сохранённые UNKNOWN; неподтверждённые harness явно отмечены.

## Proposed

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

## Backlog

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
- [ ] Тесты: `tempfile::tempdir()` в тестах `automation_jobs`; регрессия на limits после `globalThis.`; rerun нисходящего шага при ненулевых revisions.
- [ ] CI-флейки: recovery e2e «Codex did not reconcile the crash turn with the same owner»; ETXTBSY в тестах codex fake-binary.

Из плана [`docs/plans/workflow-step-resume-leader.md`](docs/plans/workflow-step-resume-leader.md) ещё не сделаны: PR C (leader) и PR D (`ask<T>`, named agents, `run()`, example, deploy).

# ChatGPT answer-ready follow-ups (PR #284; 2026-12-12)

- Явный `shutdown` ждёт активного observer и, при неопределённом результате, дополнительную сверку с bezbrowser без общего бюджета закрытия: медленный, но отвечающий bezbrowser может задержать ответ дольше 10 секунд. Ограничить ожидание общим бюджетом, чтобы вызывающий получал `Unavailable` и мог повторить shutdown. Замечание CodeRabbit по a2431ed.
- Живая проверка: после деплоя herder проверить событие `answer-ready` на настоящем ответе ChatGPT во вкладке herder в Profile 4 (userScripts: available) и записать результат.

## Остатки ревью #248/#275
Срез на 2026-12-12: PR #248 — 9, PR #275 — 10 неразрешённых inline threads. Пункты ниже опираются на готовые bounded-инструкции из блоков CodeRabbit `Prompt to fix issue` и на дополнительные findings из `Prompt to fix all issues` в телах review. Общий порядок из aggregate prompt: проверить замечание по текущему коду и исправлять только всё ещё актуальное, минимально. Ссылки ведут к исходным промптам/reviews. Код в рамках этой документационной задачи не меняется.

### PR #248 — workflow management UI/runtime
- **Сохранять `report` и квитанцию атомарно:** в пути сохранения результата через `job.result` и новые события сохранять события под той же блокировкой, что и записи журнала; объединять их по ключу вызова, чтобы повторная публикация не дублировала события. [`workflows.rs`](https://github.com/megamen32/agent-herder/pull/248#discussion_r4899577228)
- **Не терять подтверждение при Resume:** в обработке `immediate_effect_intents`, Resume и `record_outcome` хранить подтверждённый исход отдельно от журнала продолжения, чтобы исключение вызова из нового исходника не стирало подтверждение. После сбоя intent без квитанции всё ещё должен блокировать Resume и требовать reconciliation; отдельно покрыть подтверждённые receipts, исключённые из intent-списка. [`workflows.rs`](https://github.com/megamen32/agent-herder/pull/248#discussion_r4899577235)
- **Не повторять неподтверждённый POST:** в `execute_http_request` классифицировать 504 после отправки изменяющего запроса как `UNCONFIRMED_EXTERNAL_EFFECT`, не позволяя `retry()` повторно отправить POST. Сохранить обычную обработку отказа до отправки и повторы GET. [`workflows.rs`](https://github.com/megamen32/agent-herder/pull/248#discussion_r4899577239)
- **Отделить успешный POST от ошибки сохранения cookies:** после подтверждённого ответа `capture_cookies` ошибка локального хранилища должна повторять только запись, а не POST; если локальное сохранение невозможно, вернуть ошибку без разрешения повторной отправки мутации. [`workflows.rs`](https://github.com/megamen32/agent-herder/pull/248#discussion_r4899577242)

### PR #275 — session search
- **Не объявлять индексацию, если окно не сохранило строк:** в `index_snapshot.rs` возвращать отдельный результат, когда ни одну строку не удалось разместить и сохранить; сохранить понижение покрытия, но не сообщать об успехе и не засчитывать обновление. Повтор окна с уже сохранёнными строками должен вернуть `Unchanged`. [`index_snapshot.rs`](https://github.com/megamen32/agent-herder/pull/275#discussion_r4899837477)
- **Различать native и positional ID по признаку, а не префиксу:** в сопоставлении использовать `positional_id` входной строки и не делать предположений по префиксу сохранённых ID; positional-строки сопоставлять только при однозначной паре. [`message_index.rs`](https://github.com/megamen32/agent-herder/pull/275#discussion_r4899837482)
- **Понижать покрытие при отбрасывании строки:** передавать факт отбрасывания строки без positional ID в `force_partial` той же транзакции; не присваивать строке позиционный ID. Если окно содержит только неизменённую `a` и ничего не отброшено, оставить полное покрытие. [`message_index.rs`](https://github.com/megamen32/agent-herder/pull/275#discussion_r4899837492)
- **Соблюдать единый контракт phrase search для датированного запроса:** проверять всю фразу как один элемент, сохранив ограничения длины и недопустимых символов; повторяющиеся слова не должны отклоняться как отдельные термы. [`messages.rs`](https://github.com/megamen32/agent-herder/pull/275#discussion_r4899837541)
- **Известный bounded-риск вне найденных unresolved threads:** в `PhaseRunner.stop_child` (`run_phase.py`) проверять завершение всей группы процессов, а не считать завершение родителя завершением группы; исходный review thread для этого пункта не найден.
- **Регистрация remote Codex из свежего seed:** исправить несовместимость owner-bootstrap и общего валидатора, из-за которой свежий seed v5 отклоняется, хотя подготовленный v4 принимается; добавить проверку штатного bootstrap с текущими generation и file identity. [Aggregate review #275](https://github.com/megamen32/agent-herder/pull/275#pullrequestreview-6314529301)
- **Не сохранять текст наблюдения без разрешённого экспорта:** определить и соблюдать правила хранения/удаления распознанного текста v5 для status/observation вызовов без archive-файла; в явном Codex export не оставлять запись в базе при отказе `Archive.save`. [Aggregate review #275](https://github.com/megamen32/agent-herder/pull/275#pullrequestreview-6314529301)
