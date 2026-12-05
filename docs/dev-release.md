# Короткий dev-release контур

Для первого изолированного запуска из исходников см. [документ про dev-инстанс](dev-instance.md).

Короткие команды поверх существующего guarded rollout:

    cargo build --locked --release --manifest-path crates/herder-http/Cargo.toml
    python3 deploy/fleet/dev-release.py --rust-binary crates/herder-http/target/release/herder-http build --sha HEAD
    python3 deploy/fleet/dev-release.py green --sha <sha> --apply
    python3 deploy/fleet/dev-release.py --release-proof <proof> promote --sha <sha> --apply
    python3 deploy/fleet/dev-release.py --release-proof <proof> rollback --apply
    python3 deploy/fleet/dev-release.py stop --apply

В status установленный релиз называется blue, staged-кандидат — green.
Green сверяет бинарник с манифестом релиза. Команды promote и rollback вызывают
rollout-rust-http.py, который проверяет право на выкладку и текущую ревизию,
перезапускает службу и сверяет путь запущенного процесса. Обёртка не меняет current и systemd drop-in напрямую.
Без --apply promote, rollback и stop печатают план и ничего не меняют в
live-сервисе.

Перед promote кандидат должен быть потомком установленной ревизии и входить
в origin/main. Готовность MCP подтверждается ответом native tools/list от нового
процесса с настроенными Host и Origin, а не только статусом systemd. Это
локальная проверка приложения; внешний прокси проверяется отдельно.
Rollback между Rust-релизами восстанавливает сохранённые node-config и
drop-in целиком; текущие параметры origin, порта и профилей их не заменяют.
Без полного снимка откат не выполняется.
