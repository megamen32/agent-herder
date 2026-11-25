# Codex native recovery: 503 continuation checkpoint

Дата: 2026-11-25

## Симптом и RED

Codex завершал ход с `unexpected status 503 Service Unavailable` на
`ocx.bezrabotnyi.com/v1/responses`. Реальный transcript использует
`codex_error_info.http_connection_failed.http_status_code=503`.

До исправления focused-тест классифицировал такой turn как `Retryable`, а не
как transient/throttled policy failure; fallback-ветка `UseQuotaPolicy` не
включалась.

## Изменение и GREEN

- recovery читает camelCase и snake_case варианты Codex error fields;
- HTTP 503 в `http_connection_failed` направляется в существующую
  `UseQuotaPolicy` ветку;
- recovery receipt использует тот же разбор ошибок;
- cold fallback сохраняет pending unsubscribe до подтверждения exact cold state;
- после unsubscribe через shared proxy recovery открывает тот же pinned profile
  через отдельный stdio app-server, чтобы другой клиент не удерживал thread в
  тёплом состоянии; provider/profile на диске не меняются.

Проверки:

- `snake_case_503_uses_quota_policy_for_transient_outage` — GREEN;
- модуль Codex recovery — 10/10 GREEN;
- `capacity_prefers_an_allowed_fallback_with_positive_quota` — GREEN;
- `recovery_separates_a_lost_turn_from_a_native_stop` — GREEN.
- `only_owner_stop_evidence_fences_recovery` — GREEN;
- real `codex_recovery_stand.py` на pinned Codex 0.170.0 — PASS:
  `receipt_state=confirmed`, `fallback_requests=1`,
  `other_account_blocked=true`, `owner_restart_repeat=0`,
  `crash_owner_restart_repeat=0`, `native_profile_unchanged=true`.

## Статус

Первый вариант, допускавший `systemError` как cold-доказательство, был
отброшен: он дал `source_requests=3` и `fallback_requests=0`, то есть Codex
отправлял fallback обратно на исходный endpoint. Финальный вариант не
допускает тёплый resume и проходит consumer stand через private stdio
app-server.

Полный CI и штатная выкладка ещё не выполнялись; до них результат остаётся
candidate. Live consumer proof для изолированного стенда получен.

## Предыдущая попытка rollout

Checkpoint `d61a4960` был остановлен штатным main-guard до переключения:
`release_candidate_not_in_main`. Reconciliation не повторяла установку: remote
packet уже отсутствовал, а текущий read-only snapshot `server-44` оказался
новее исходного baseline (`192da6d3`); authority status подтвердил
`occupancyState=free`, `lease=null`, `reconcileRequired=false`. Live-процесс
этой попыткой не менялся.
