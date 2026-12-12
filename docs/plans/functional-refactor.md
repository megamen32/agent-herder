# План перехода к functional core / imperative shell

Правило владельца: бизнес-решения принимают чистые функции — данные на входе, решение на выходе.
Часы, сеть, процессы, файлы, БД и логи остаются на краях в тонких адаптерах.
Каждая чистая функция получает табличный unit-тест без I/O, часов, `sleep` и временных каталогов.
Интеграционные проверки оставлять минимальными: один сквозной путь с уникальным `TempDir`.
При изменении старого смешанного кода сначала выделять решение за прежним интерфейсом, затем менять поведение.
Полные требования приведены в [AGENTS.md](../../AGENTS.md) и [docs/functional-core.md](../functional-core.md).

## Порядок выполнения

1. **Волна 1 — надёжность и CI:** R11–R18, R30–R32, R34. Задачи R29 (после R24) и R33 (после R19, R20) идут сразу после своих зависимостей из волны 2. Сначала exactly-once запуск, отмена, восстановление и флапающие тесты.
2. **Волна 2 — независимые workflow-решения:** R1, R3–R10, R19–R28 могут выполняться разными воркерами параллельно, если не правят один файл.
3. **Волна 3 — один файл строго последовательно:** в `workflows.rs`: R1 → R2 → R3 → R4 → R5 → R6 → R7; в `process_resources.rs`: R31 → R32; в `codex/create.rs`: R24 → R29.
4. Один пункт — одна ветка и один PR. Не пересекаться с открытыми PR и не менять их файлы без явной координации.
5. Для каждого PR: один круг ревью, затем merge только при зелёном CI и выполненном чек-листе ниже.

## Задачи

### Workflow и owner-policy

**R1. Таймауты `ask`.** Зависимость: независимо.
- **Файл:** `crates/herder/src/workflows.rs:1559–1603`; смешаны чтение `unix_ms()` и выбор wall/idle timeout.
- **Вынести:** `decide_ask_timeout(call, dispatch, now_ms) -> Option<AskTimeout>`; текст ошибки оставить адаптеру.
- **Юнит-тест:** шесть строк: нет `max_ms`, граница/до wall deadline, нет `timeout_ms`, граница idle, активность позже dispatch.
- **Готово когда:** прежние сроки сохранены; helper удалён либо передаёт `now_ms`; старые и табличные тесты зелёные.

**R2. Планировщик workflow tick.** Зависимость: после R1.
- **Файл:** `crates/herder/src/workflows.rs:2137–2482`; цикл одновременно выбирает действия, меняет registry и запускает Tokio-задачи.
- **Вынести:** `decide_workflow_tick(now_ms, jobs, owns_legacy_jobs, slot_limits, occupied, inflight) -> Vec<TickAction>` для cancel/resume/advance/poll/slot/dispatch/noop.
- **Юнит-тест:** семь случаев: чужая, отменяемая, signed finding, interrupted, timer, ask с занятым и свободным слотом.
- **Готово когда:** `tick` читает snapshot и применяет `TickAction`, без ветвей политики; решение для следующего ask в том же tick учитывает исход допуска предыдущего (отказ `record_dispatch_attempt` не занимает слот, `inflight` перепроверяется под блокировкой при применении) и покрыто юнит-тестом; старые тесты зелёные.

**R3. Переход `advance`.** Зависимость: после R2.
- **Файл:** `crates/herder/src/workflows.rs:3130–3335`; JS-выполнение, часы, registry и решение следующего состояния смешаны.
- **Вынести:** `decide_advance_transition(step, pending, journal, events, now_ms) -> AdvanceDecision` для complete/fail/continue/wait.
- **Юнит-тест:** восемь случаев: completed, failed, недопустимый wait, now, log, phase, sleep, нулевой timer wait.
- **Готово когда:** journal/events/errors/`due_at` прежние; shell только исполняет шаг и сохраняет готовое решение.

**R4. Обработка результата polling ask.** Зависимость: после R1, R2.
- **Файл:** `crates/herder/src/workflows.rs:3759–3810`; stale poll, answer, read error, retry и timeout выбираются рядом с registry и I/O.
- **Вынести:** `decide_ask_observation(now_ms, poll_current, call, dispatch, observed) -> AskObservationDecision`.
- **Юнит-тест:** stale poll; wall timeout с/без terminal turn; read error; новый answer; пустой success; error outcome.
- **Готово когда:** сохранён порядок remote poll и эффектов; `apply_ask_observation` только собирает факты и применяет решение.

**R5. Остановка истёкшего ask.** Зависимость: после R1, R4.
- **Файл:** `crates/herder/src/workflows.rs:3823–3915`; маршрут stop, request key, reply и retry выбираются вместе с сетью и registry.
- **Вынести:** `decide_expired_ask_stop(now_ms, stop_retry_at, remote, session_ref, delivery_key, workflow_id, call_key, stop_reply) -> ExpiredAskStopDecision`.
- **Юнит-тест:** backoff, нет session ref, local/remote route, acknowledged interrupt, пустой/ошибочный reply с retry.
- **Готово когда:** стабильны тот же ключ Stop и период retry; shell делает один сетевой вызов выбранного маршрута.

**R6. Dispatch агента.** Зависимость: после R2.
- **Файл:** `crates/herder/src/workflows.rs:4032–4403`; validation, routing, fallback, delivery и persistence находятся в одной функции.
- **Вынести:** `decide_agent_dispatch(AgentDispatchInput) -> AgentDispatchDecision` для fail/reserve/deliver/retry/persist dispatch.
- **Юнит-тест:** пустой prompt, invalid effort, local/fleet, unavailable mutation, delivery effect none, receipt, native turn.
- **Готово когда:** request key, route, metadata и ошибки прежние; `dispatch_agent` лишь собирает input, вызывает port и применяет план.

**R7. Политика retry ask.** Зависимость: после R1, R4, R5.
- **Файл:** `crates/herder/src/workflows.rs:4464–4839`; классификация ошибок/quota и retry/fallback/stop размазаны по closures записи.
- **Вынести:** `decide_ask_failure(now_ms, call, dispatch, error, terminal_turn, read_error) -> AskFailureDecision`.
- **Юнит-тест:** transient до/после лимита, quota с/без fallback, permanent, mutating ask, read и idle timeout.
- **Готово когда:** retry classes и stable keys не меняются; closures сохраняют решение, не принимают политику.

**R8. DeepSeek drive.** Зависимость: независимо.
- **Файл:** `crates/herder/src/workflows/deepseek.rs:146–405`; options, stages, timeout, envelope, session/message/state смешаны.
- **Вынести:** `decide_deepseek_transition(now_ms, DeepseekTransitionInput) -> DeepseekTransition`.
- **Юнит-тест:** invalid options/tool/effect, reconcile, ready, waiting до/после timeout, final и tool-call envelope.
- **Готово когда:** protocol, UNKNOWN mutation refusal и persisted stages прежние; `drive_deepseek` — только shell.

**R9. DeepSeek plan и replay mutation.** Зависимость: после R8.
- **Файл:** `crates/herder/src/workflows/deepseek.rs:544–674`; replay, UNKNOWN/Accepted и tool execution смешаны.
- **Вынести:** `decide_deepseek_plan_step(resume, state, prior_results, step, outcome) -> DeepseekPlanDecision`.
- **Юнит-тест:** saved read, batch reads, resumed Started/Unknown mutation, successful/error mutation, unknown delivery.
- **Готово когда:** Started/Unknown/Accepted mutation не повторяется; loop применяет решение без JoinSet, registry и port.

**R10. CodeRabbit owner-policy.** Зависимость: независимо.
- **Файл:** `crates/herder/src/workflows/coderabbit.rs:66–85`; чтение private policy file смешано с authorisation finding/repo/branch/SHA/size.
- **Вынести:** `validate_owner_policy(policy, args, finding_size) -> Result<(), OwnerPolicyError>`.
- **Юнит-тест:** valid/invalid policy, другой repo/PR/branch/head, пустой и oversized finding.
- **Готово когда:** matching signed finding проходит, остальные отвергаются прежне; `OwnerRepair::policy` только читает и десериализует.

### Отмена, процесс и восстановление

**R11. Remote controller tick.** Зависимость: независимо.
- **Файл:** `crates/herder/src/process/remote_controller.rs:317–451`; prepare/reconcile/start/cancel и запрет replay смешаны с RPC/store/hooks.
- **Вынести:** `remote_tick_decision(RemoteTickFacts) -> RemoteTickDecision` для finish/reconcile/prepare/cancel/start/persist/unknown.
- **Юнит-тест:** отсутствующий handle, valid permit, cancel, `can_start=false`, live+tick error, terminal receipt.
- **Готово когда:** порядок Prepare/одного Start/Cancel и запрет replay сохранены; адаптер только применяет решение.

**R12. Потерянный локальный supervisor.** Зависимость: независимо.
- **Файл:** `crates/herder/src/process/storage.rs:780–835`; файловые наблюдения и часы смешаны с выбором ObservationLost/Unknown.
- **Вынести:** `lost_supervisor_decision(LostSupervisorFacts) -> LostSupervisorDecision`.
- **Юнит-тест:** rebooted/empty scope/нет доказательств, held lock, Attach, Prepared.
- **Готово когда:** terminal receipt создаётся только по тем же kernel/boot evidence; `reconcile` делает одно выбранное действие.

**R13. Supervision stop дерева процесса.** Зависимость: независимо.
- **Файл:** `crates/herder/src/process/worker.rs:176–364`; poll/cancel/hook/deadline/SIGTERM/SIGKILL и save смешаны.
- **Вынести:** `supervision_decision(now_ms, SupervisionFacts) -> SupervisionDecision`.
- **Юнит-тест:** cancel, deadline, hook error, до/после grace, root exited и пустые descendants.
- **Готово когда:** граница SIGTERM/SIGKILL и completion reason прежние; loop снимает факты и исполняет решение.

**R14. Допуск deadline watchdog.** Зависимость: независимо.
- **Файл:** `crates/herder/src/process/remote_deadline.rs:71–126`; permit/boot/state/readiness и watchdog смешаны с ФС/clock/process I/O.
- **Вынести:** `deadline_admission_decision(now_boot_ms, DeadlineAdmissionFacts) -> DeadlineAdmissionDecision`.
- **Юнит-тест:** local, expired permit, boot changed, missing/different state, valid digest+lock+watchdog.
- **Готово когда:** watchdog и rejection codes прежние; `admit` не содержит policy кроме применения решения.

**R15. Remote endpoint transition.** Зависимость: после R11, R14.
- **Файл:** `crates/herder/src/process/remote_endpoint.rs:60–247`; request parsing, store/files/clock/randomness и idempotent start смешаны.
- **Вынести:** `endpoint_transition(now_ms, request, EndpointFacts) -> EndpointDecision`.
- **Юнит-тест:** prepare new/reused, start new/same/different permit, reconcile expired, cancel unlaunched.
- **Готово когда:** exactly-once start и deadline прежние; endpoint собирает snapshot и применяет команду.

**R16. Durable handoff после HumanStop.** Зависимость: независимо.
- **Файл:** `crates/herder/src/application/scoped_stop.rs:891–1074`; quarantine/holds/claim/submit outcome выбираются в SQLite/native I/O.
- **Вынести:** `handoff_decision(HandoffFacts) -> HandoffDecision`.
- **Юнит-тест:** invalid intent, migration/wait/claim hold, unsettled, matching admission, not-sent, unknown/foreign receipt.
- **Готово когда:** hold/quarantine блокируют submit, receipt только exact target; адаптер materializes facts и применяет решение.

**R17. Reconcile delivery task.** Зависимость: после R16.
- **Файл:** `crates/herder/src/application/scoped_stop/task_reconcile.rs:159–319`; SQL/ACL/native reader/UTC и finalization смешаны.
- **Вынести:** `delivery_reconciliation_decision(DeliveryReconciliationFacts) -> DeliveryReconciliationDecision`.
- **Юнит-тест:** invalid binding, confirmed receipt, absent/foreign/recovered receipt, pending, confirmed finish.
- **Готово когда:** новая доставка не запускается; result bytes и finalization прежние; async shell делает только выбранные запросы.

**R18. Exact session interrupt.** Зависимость: после R16.
- **Файл:** `crates/herder/src/application/scoped_stop.rs:1129–1213`; HumanStop, ledger, receipt и native outcome классифицируются в DB/native adapter.
- **Вынести:** `interrupt_decision(InterruptFacts) -> InterruptDecision`.
- **Юнит-тест:** acknowledged/not-sent/unknown/foreign prior turn, held, no receipt, interrupted, outcome unknown.
- **Готово когда:** exact stored receipt прерывается не более одного раза на intent; транзакция и adapter только применяют решение.

**R19. Recovery cohort discovery.** Зависимость: независимо.
- **Файл:** `crates/herder/src/application/scoped_stop/session_recovery/discovery.rs:145–320`; fairness, budget и candidate eligibility смешаны с Instant/listing/DB.
- **Вынести:** `recovery_scan_plan(...) -> RecoveryScanPlan` и `recovery_candidate_decision(facts) -> RecoveryCandidateDecision`.
- **Юнит-тест:** no cohort, native/workspace first до halfway, exhausted limit, registered, missing ancestor, invalid/held owner.
- **Готово когда:** source order, limits и запрет чужой/held session прежние; adapter только исполняет план.

**R20. Missing receipt recovery.** Зависимость: независимо.
- **Файл:** `crates/herder/src/application/reconcile.rs:379–412`; recoverability и unknown transition выбираются внутри SQLite transaction.
- **Вынести:** `missing_receipt_recovery_decision(Option<IntentRecoveryState>) -> MissingReceiptDecision`.
- **Юнит-тест:** нет intent; dispatching/admitted без receipt; already unknown; dispatching с receipt; confirmed/rejected.
- **Готово когда:** обновляются только прежние dispatching/admitted без receipt; transaction читает факт и применяет решение.

### Адаптеры и доставка

**R21. Исход callback delivery.** Зависимость: независимо.
- **Файл:** `crates/herder/src/application/completion.rs:269–347`; outbox lease, сеть и classification complete/release/unsettled смешаны.
- **Вынести:** `callback_attempt_decision(parent, attempt) -> CallbackAttemptDecision`.
- **Юнит-тест:** receipt Some/None, unknown parent, temporary error, `claude-web` error с/без retry.
- **Готово когда:** `deliver_due` только исполняет готовое решение; поведение каждой строки таблицы прежнее.

**R22. Overdue callback notice.** Зависимость: независимо.
- **Файл:** `crates/herder/src/application/completion.rs:349–403`; JSON/state/type/clock и enqueue notice смешаны.
- **Вынести:** `overdue_notice(record, now_ms, timeout_ms) -> Option<OverdueNotice>` со stable event id/payload.
- **Юнит-тест:** до/на timeout, finished normal/unsupported, existing failure payload, нет времени создания/первой попытки.
- **Готово когда:** набор notices прежний; shell передаёт единый `now_ms` и сохраняет только решения.

**R23. Callback descriptor.** Зависимость: после R21.
- **Файл:** `crates/herder/src/application/completion.rs:158–225`; SQLite/JSON и enrollment/disabled/parent/route смешаны, ошибки маскируются `.ok().flatten()`.
- **Вынести:** `describe_callback(CallbackDescriptorInput) -> CallbackDescriptor`, сохранив ошибку чтения отдельно от отсутствия.
- **Юнит-тест:** enrolled, disabled, no attribution/parent/route, route+native turn.
- **Готово когда:** публичные статусы прежние, ошибка чтения не выглядит как отсутствие данных; чтение только собирает input.

**R24. План создания Codex.** Зависимость: независимо.
- **Файл:** `crates/herder/src/adapters/codex/create.rs:57–95`; cwd filesystem observation, address и native create outcome смешаны.
- **Вынести:** `create_plan(options, CwdObservation, current_instance) -> Result<CreatePlan, CreateRefusal>`.
- **Юнит-тест:** no cwd, valid directory/canonical cwd, non-dir, non-canonical, other instance, empty/oversized key.
- **Готово когда:** ответы и запрет повторного create при unknown прежние; adapter только собирает observation и выполняет план.

**R25. OpenCode recovery gate.** Зависимость: независимо.
- **Файл:** `crates/herder/src/adapters/opencode/recovery.rs:112–239`; boundary/quota/model/owner deadline выбираются между HTTP и state reads.
- **Вынести:** `recovery_step(RecoveryStepInput, now_ms) -> RecoveryDecision`.
- **Юнит-тест:** invalid message, changed boundary, model change, quota/non-quota, changed observe data, revoked/expired owner permission.
- **Готово когда:** прежние отказы и порядок native операций сохранены; adapter выполняет только следующий шаг.

**R26. Однозначное native session resolution.** Зависимость: независимо.
- **Файл:** `crates/herder/src/bin/herder_native_stdio/owner_multi.rs:116–151`; dedupe/RPC/errors/unique choice смешаны.
- **Вынести:** `native_resolution_decision(seen, results) -> NativeResolution` для unique/not found/ambiguous.
- **Юнит-тест:** empty, duplicate same ref, two refs, only refusal/error с diagnostic, duplicate harness/node без второго вызова.
- **Готово когда:** ambiguity запрещает выбор; network layer собирает результаты, pure function выбирает итог.

**R27. Capacity route diagnostics.** Зависимость: независимо.
- **Файл:** `crates/herder/src/adapters/codex/capacity_route.rs:13–45,70–109`; overload/dedupe/spawn и DNS/`ip route`/VPN classification смешаны.
- **Вынести:** `capacity_observation_decision(turn, seen)` и `classify_route(host, resolved_ip, route_device, vpn_interface_present)`.
- **Юнит-тест:** non-overload/no id/seen/new id; invalid endpoint, DNS failure, no route, `wg0`, `eth0`, unknown device.
- **Готово когда:** spawn failure не теряет будущую диагностику; формат и fail-open route result прежние; I/O только в adapter.

**R28. Стабильная доставка owner callback.** Зависимость: после R21, R23.
- **Файл:** `crates/herder/src/application/completion.rs:158–403`; связать выделенные решения descriptor, overdue notice и callback attempt без возврата policy в SQLite/network shell.
- **Вынести:** не новый общий абстрактный слой; оставить три малые функции R21–R23 и явный порядок их применения.
- **Юнит-тест:** общий unit не нужен; сохранить таблицы R21–R23 и один существующий интеграционный delivery path с уникальным `TempDir`.
- **Готово когда:** чтение ошибки не маскируется, duplicate notice не создаётся, callback не повторяется после final outcome.

## Нестабильные тесты

**R29. Codex create и fake-script fixtures.** Зависимость: после R24.
- **Файл:** `crates/herder/src/adapters/codex/create.rs:153–192,242–254`; `control.rs:1063–1064,1327–1328`. `sleep(1)` против 100 ms, запись+запуск scripts и таймаут классифицируются вместе.
- **Вынести:** `classify_create_result(sent, CreateResponse, timed_out) -> NativeCreateOutcome` и `classify_rpc_completion(sent, reply, timed_out) -> RpcDecision`.
- **Юнит-тест:** not sent, confirmed, timeout unknown, transport/invalid address unknown; matching/mismatched RPC reply.
- **Готово когда:** process tests используют свой `TempDir`, закрывают script до запуска и синхронизируются каналом/барьером; один `thread/start`; нет `sleep`/гонки `ETXTBSY`.

**R30. Lease queue без общего PID-каталога.** Зависимость: независимо.
- **Файл:** `crates/herder/src/application/lease_queue.rs:445–493`; общая папка `lease-concurrent-<pid>` смешивает file scenario и decision.
- **Вынести:** `decide_lease(state, operation, now_ms) -> LeaseDecision` для owner/queue/notifications.
- **Юнит-тест:** grant a, enqueue b, release предлагает b, до/на expiry.
- **Готово когда:** один integration test использует собственный `tempfile::TempDir`; параллельные writers имеют одного owner и повтор не видит старое состояние.

**R31. Срок файловых деклараций.** Зависимость: независимо.
- **Файл:** `crates/herder/src/application/process_resources.rs:83–132`; `claim::now_seconds()` скрыт в parse/validation.
- **Вынести:** `declaration_expiry(expires_at, now_ms) -> Result<ExpiryDecision, ExpiryError>`.
- **Юнит-тест:** ровно/до/после now, leap day, empty и invalid timestamp.
- **Готово когда:** read/write получает `now_ms`; advisory flag и exact-principal scenario сохранены в integration test с уникальным `TempDir`.

**R32. Авторизация Set/Remove декларации.** Зависимость: после R31.
- **Файл:** `crates/herder/src/application/process_resources.rs:696–761`; один async test смешивает idempotency, owner bytes и authorization.
- **Вынести:** `decide_declaration(principal, operation, existing) -> DeclarationDecision` для insert/replace/remove/reject/not found.
- **Юнит-тест:** alice set new/same, owner remove, чужой remove, missing remove.
- **Готово когда:** один сквозной файловый test остаётся на `tempfile::TempDir`; чужой Remove не меняет owner bytes.

**R33. Crash-recovery CI без polling sleep.** Зависимость: после R19, R20.
- **Файл:** `tests/native/codex_recovery_stand.py:648–718`, `.github/workflows/fleet-session.yml:137–143`; scan cadence и fixed `sleep(3)` скрывают причину timeout.
- **Вынести:** `decide_crash_recovery(observation, now_ms) -> RecoveryDecision` для dispatch/wait/already recovered.
- **Юнит-тест:** same/different owner, activation on/off, interrupted/changed turn, matching receipt, до/на scan due.
- **Готово когда:** CI ждёт наблюдаемое событие либо injected schedule; timeout сохраняет owner/activation/turn/receipt snapshot и подтверждает одну receipt той же сессии.

**R34. Recovery receipt test homes и протокол.** Зависимость: независимо.
- **Файл:** `crates/herder/src/bin/herder_native_stdio/owner_recovery_receipt_tests.rs:259,298,344–371`; `scoped_profile.rs:1144–1240`; PID/nanosecond homes и `sleep`.
- **Вынести:** `classify_recovery_receipt(request, observed, now_ms) -> ReceiptDecision`.
- **Юнит-тест:** matching turn, mismatch turn/owner, pending до deadline, timeout на deadline.
- **Готово когда:** все homes создаются отдельным `TempDir`; fixtures используют channel/barrier, тесты независимы от порядка и параллельного запуска.

## Чек-лист приёмки каждого PR

- [ ] Новая чистая функция не выполняет I/O и получает время, конфигурацию и наблюдения аргументами.
- [ ] Есть табличный unit-тест для каждой чистой функции: без файлов, сети, процессов, `sleep`, fake clock и общего tempdir.
- [ ] Адаптер только читает факты и применяет решение; в нём нет ветвлений бизнес-политики.
- [ ] Старые тесты зелёные; список упавших тестов сравнивать с базой (main), известные флапы (см. AGENTS.md и раздел «Нестабильные тесты») не считать регрессией, но и не игнорировать новые падения; новые unit-тесты запускаются отдельно и в полном наборе.
- [ ] Каждый нужный интеграционный тест минимален и использует уникальный `tempfile::TempDir`.
