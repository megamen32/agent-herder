# Убрать хардкоды харнессов из ядра herder

Статус: сделано. Необъявленные флаги выключены. Локальные привязки до initialize описаны в `adapters/profiles.rs`. Строки данных проверяет `scripts/arch-guard`; при удалении данных удаляйте и соответствующую запись allowlist. Ниже — исходный план и инвентаризация до миграции.
Правило владельца: в ядре НИ ОДНОГО ветвления по имени харнесса/адаптера. herder -> adapters, не наоборот.
Поведение = capabilities, которые объявляет адаптер (AHAP) + runtime settings (config_get/set, per-session settings).

## Инвентаризация (grep по crates/herder/src, не тесты): ~156 мест
- src/bin/herder_native_stdio/* : 46 (owner_opencode 13, scoped_profile 11, owner_callbacks 5, zcode 3, ...)
- src/application/* : 54 (launcher_read 12, launcher_mutation 7, model_quotas 7, launcher_quota 6, launcher_cold 6, launcher_models 4, launcher_admission 4, launcher_settings 3, scoped_stop/* 6)
- src/adapters/* : 23+ (ahap_opencode.rs 21 - это сам адаптер-слой, но тоже должен идти по capabilities, не по имени)
- domain: recovery.rs:27 (turn_id по "codex"), adapter.rs:336 (chatgpt userio_preclick)
- workflows.rs:502, 4669, 5608; deferred/mod.rs:182; watchdog (chatgpt) x2; import_waits.rs
- Отдельно: LLM-судья/автопилот session_autopilot/policy.rs:85-86 (`harness == "codex"`, ingress "codex-stop-hook-v1").
Полный список с file:line: inventory-raw.txt.

## Модель
Адаптер объявляет в capabilities (handshake AHAP), примеры флагов:
- stop_hook (ingress_id: строка от адаптера) - есть хук остановки хода, судья/автопродолжение применимы
- single_turn (Instant): один ход за раз, автопилот сам продолжает сессию
- queue_native / cold_queue, native_interrupt, scan_workspaces, quota_provider (kind), browser_transport, id_kind для recovery (turn_id/thread_id), fallback_allowed, attachments_inline ...
Ядро: `fn decide(caps: &Caps, settings: &Settings, snapshot) -> Decision` - чистые функции, юнит-тест на каждую. Не объявлена capability = она false (адаптер этого не умеет). Никаких предупреждений и human_request: это обычное значение по умолчанию. Обязательность набора capabilities проверяется один раз при handshake AHAP (нет блока capabilities = адаптер несовместим с контрактом, видно сразу при подключении), а не в каждом месте решения.
Runtime settings: config + per-session (напр. autopilot.judge=on/off, mode), НЕ имя харнесса.
Миграция: адаптеры (ahap_contract) получают поля caps; для существующих харнессов caps задаются В АДАПТЕРЕ/его манифесте (там имя допустимо). Ядро читает только caps.
arch-guard в CI: запрещает литералы имён харнессов в ядре (allowlist сокращается до нуля).
