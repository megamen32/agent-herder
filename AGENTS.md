

<!-- owner-rule:no-personal-phone-tests:2026-10-23:begin -->
## СТРОГОЕ ПРАВИЛО ВЛАДЕЛЬЦА: тестовые звонки только Matrix
Решение владельца от 23.10.2026 02:36 UTC. Действует постоянно, в любое время суток, для всех агентов, дочерних сессий, проверок, демонстраций, канареек и приёмки. Это более позднее ограничение заменяет прежние общие разрешения на голосовые тесты.

1. Запрещено звонить на реальный телефон владельца или любого человека ради разработки, проверки, отладки, демонстрации, приёмки или проверки эскалации. Нельзя использовать PSTN/GSM/SIM/внешний SIP, Android dialer, телефонный fallback или перенаправление для такого теста. Нельзя будить владельца звонком, сигналом вызова либо уведомлением о тесте.
2. Голосовые тесты проводятся только между отдельными тестовыми бот-аккаунтами Matrix/MatrixRTC в изолированной тестовой комнате: агент звонит тестовому агенту/самому себе. Личный аккаунт Matrix владельца, его рабочая комната и его мобильный клиент не являются тестовым собеседником. Перед вызовом подтвердить тестовые account_ref, target и room_id и отсутствие телефонного маршрута/fallback. Если изоляция неизвестна, вызов не выполнять.
3. Немедленно прекратить уже идущий тестовый вызов человеку и отменить относящиеся к нему ожидающие/повторные вызовы. UNKNOWN/accepted вызов не повторять; читать квитанцию и состояние. Не делать новый звонок для проверки этого запрета.
4. Общие фразы «протестируй», «проверь end-to-end», «разрешаю тесты», старые QA-разрешения и наличие контакта/токена не дают разрешения звонить человеку. Исключение возможно только по НОВОМУ явному указанию владельца на конкретный реальный адресат и конкретный звонок. Не запрашивать его ради продолжения обычных тестов: использовать Matrix.
5. Не маркировать тест как боевой инцидент для обхода правила. Тестовые события должны идти в тестовые контакты/комнаты без эскалации на телефон. Настоящие нетестовые инциденты и явно заказанные владельцем реальные звонки сохраняют отдельную действующую политику; не отключать всю связь или чужие вызовы.
6. Руководитель передаёт это правило каждому уже назначенному голосовому/уведомительному исполнителю и включает его в существующий TEST_ACCESS/план приёмки. Доказательство приёмки: тестовые Matrix-участники и квитанция; реальных телефонных наборов/уведомлений владельцу ноль.
<!-- owner-rule:no-personal-phone-tests:2026-10-23:end -->

## Release occupancy and guard policy

`releaseOccupancy` and its controller guard are best-effort coordination. They
must not block an authorized Agent Herder rollout when the controller is
disabled, unavailable, or temporarily broken. Use the explicit
`herder-recovery-rollout --tactical-bypass` path when the operator authorizes
it, and save the bypass receipt beside the rollout journal.

The bypass covers the occupancy controller only. Every rollout still verifies
the exact target and host identity, candidate source and artifact hashes,
installed process generation, revision ancestry, compare-and-swap before the
mutation, and the existing rollback evidence. Keep the project and service OS
locks during the effect. A bypass never authorizes a merge, changes the target,
creates a second owner, or replaces live-consumer verification.

Session recovery does not consult this release guard. Technical errors continue
through the normal recovery path, and only an explicit HumanStop stops that
path.

The TypeScript `agent-herder.service` is a compatibility control plane for the
HTTP/Web/MCP surface during migration. It is not the native recovery owner.
Rust `herder_native_stdio` owns native session recovery and must be the process
whose executable, profiles, PID and receipts are checked for recovery claims.
