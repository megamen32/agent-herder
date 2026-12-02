# Обнаруженные дефекты

## 2026-11-16 — wrapper session_info не повторяет прямой MCP readback

- **Симптом:** подключённый wrapper-вызов mcp__agent_herder__session_info для существующей OpenCode-сессии ses_eac7ce778ffeFIOQrMsi8BFRzl возвращает fleet_session_native_not_ready.
- **Воспроизведение:** вызвать wrapper с sessionId, harness=opencode, hostId=roomhacker-server-100, view=compact или view=messages.
- **Фактический результат:** тот же запрос через обычный Streamable HTTP MCP-клиент к установленному 127.0.0.1:18787/mcp успешно возвращает session.id с exact ses_; поиск по этому идентификатору также возвращает ту же сессию.
- **Контекст:** live Herder и installed artifact работают; проблема относится к wrapper-маршруту/его native-readiness preflight. До отдельного исправления не использовать ошибку wrapper как доказательство отсутствия сессии.

## 2026-11-20 — незавершённая подготовка слота Broker удерживает окно выпуска

- После ошибки `pip check` в защищённом выпуске Account Broker контроллер оставил `occupancyState=unknown` и `reconcileRequired=true`. Кандидат green не запускался. Журнал переключения подтверждает, что текущий blue обслуживает запросы в состоянии `committed`.
- Это воспроизводится при ошибке подготовки до `switch` внутри `BrokerReleaseGuard`. После завершения процесса попытки закрыть ту же аренду контроллер отклоняет, пока нет подтверждения результата.
- После истечения аренды при свободной блокировке цели установленный Herder показал `stale_unknown`. Обычный `acquire` перенёс прежнюю запись в карантин и выдал новую аренду для выпуска Broker. Проверки перед продолжением описаны в [жизненном цикле выпуска](docs/canonical-release-cutover.md#effect-lifetime).

## 2026-11-20 — Installed Vibe functional smoke — isolated_browser_fixture_unverified

На push в main задача Fleet session routing / Installed Vibe functional smoke завершилась с кодом 1, сборщик вернул FAIL при проверке изолированного браузерного стенда. Воспроизведение — запустить штатную проверку установленного Vibe либо прочитать результаты запусков GitHub Actions 44746778727 (f1a31b7e) и 44760213302 (08dc81c2). В обоих случаях совпали код ошибки и ревизия тестируемого дерева с запрошенной ревизией. Обнаружено при выпуске исправления истории Codex.

## 2026-11-22. Herder отклоняет доставку в VPN-сессию Codex после более позднего пользовательского ввода

На `roomhacker-server-100` в проходах надзора около 22:26 и 22:42 МСК Herder сообщил, что VPN-чат явно остановлен, при попытке направить текущую работу. В те же интервалы Codex выполнял ходы в сессии `01a20315-99a2-7a32-8ca0-8e18081273ee` (рабочий каталог `/home/roomhacker/apps/vpn-panel`). Исходный RPC отказа и источник принятого им решения ещё требуют подтверждения.

- В `~/.local/state/agent-herder/human-stops.json` у этой сессии сохранены `active: true`, `reason: interrupted` и `turnId: 01a203b3-7618-7a31-ae9a-b777fa53c466`. В нативном журнале ровно этому ходу соответствует `turn_aborted` в `2026-11-22T14:40:34.959Z`.
- В `14:41:02.186Z` в том же журнале записано сообщение с ролью `user` и текстом «делай». В `19:38:08.841Z` начался другой ход `01a204c4-1429-7b02-832b-acf962cc7fc6`. После него в истории есть новые пользовательские сообщения, а также отдельное служебное уведомление субагента. Происхождение событий следует проверять по нативным данным.
- Нативный источник: `~/.codex/sessions/2026/11/22/rollout-2026-11-22T14-47-56-01a20315-99a2-7a32-8ca0-8e18081273ee.jsonl`. Последний из проверенных ходов завершился в `20:03:31Z`. Идентификатор прохода надзора: `2a175a09-8d1c-8333-9be1-8f0d5912d3e8`.
- Для диагностики сопоставить область и источник ограничения в установленном владельце сессии с причиной отказа. Проверить обработку более позднего человеческого ввода, перезапуска и повторной доставки. Статус `running` сам по себе не снимает Stop. Активный глобальный или унаследованный Stop, а также остановка без нового подтверждённого ввода должны соблюдаться. Первопричина открыта.

- **Второе воспроизведение (22.11, ~23:16 UTC):** у сессии `01a1f6c1-bb22-7040-b11f-e449318cfc41` (`shared-native-recovery/agent-herder`) в `human-stops.json` осталась `active:true` и `reason:interrupted` для хода `01a1fe8e-023f-7462-b356-5da85eed1159` от `2026-11-21T14:41:25Z`. После этого было новое прямое сообщение пользователя про самостоятельное Chrome-расширение Herder без runtime bezbrowser, ответ агента завершён `2026-11-22T23:12:46Z`. Но `agent_herder.deliver` с `activation:always` вернул `delivery:not_attempted` и «Чат явно остановлен. Автопродолжение заблокировано». Ограничение вручную не снимали. Проверить в регрессии различие старого `interrupted`, нового подлинного ввода человека и независимого позднего Stop; не считать нативный `idle/running` доказательством снятия Stop.

## Trim cross-device rollback copy leaves release_move_destination_conflict

On server-100, the release catalog and its rollback directory are on different filesystems. Guarded trim of the inactive 794013cc bundle into a fresh rollback subdirectory under 0eda7a3f copied bytes, then reported `release_move_destination_conflict` while the source still existed. The selector did not change. A second trim on the catalog filesystem archived the release with rename. See `herder-artifacts/guard-diag/wake-trim.log` and `wake-trim-local.log`.
