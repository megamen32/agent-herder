# Короткий dev-release контур

Короткие команды поверх существующего guarded rollout:

    python3 deploy/fleet/dev-release.py build --sha origin/main
    python3 deploy/fleet/dev-release.py green --sha <sha> --apply
    python3 deploy/fleet/dev-release.py --release-proof <proof> promote --sha <sha> --apply
    python3 deploy/fleet/dev-release.py --release-proof <proof> rollback --apply
    python3 deploy/fleet/dev-release.py stop --apply

В status установленный релиз называется blue, staged-кандидат — green.
Green проходит отдельный fake/native candidate gate. promote вызывает штатный
rollout-node.py, поэтому сохраняются lease, CAS, ancestry, readiness и
встроенный rollback. Обёртка не меняет current и systemd drop-in напрямую.
Без --apply promote, rollback и stop печатают план и ничего не меняют в
live-сервисе.

## Освобождение слота перед promote

Если оба слота заняты живым релизом и его предыдущей точкой отката, сначала
сохраните проверенный живой релиз. Команда сверяет `current`, node config,
systemd ExecStart, фактический MainPID и его HTTP listener, затем проверяет
эндпоинты сессий и политики запуска. Снимки конфигурации и systemd публикуются
одним атомарным файлом с режимом `0600`. Повтор с теми же данными сохраняет
тот же файл. Действующие файлы службы не меняются.

Используйте один foreground keeper с действующими lease и fence именно для
этого каталога и systemd unit. Keeper должен использовать административный
бинарник из живого релиза, который останется на месте. `PROOF` — путь к
свежему защищённому файлу от keeper. Следующие команды выполняются из
checkout с поддержкой `restore-point`. `LIVE`, `OLD` и `NEXT` — полные SHA
установленного релиза, предыдущей цели отката и кандидата из origin/main.

    DEV=deploy/fleet/dev-release.py
    python3 "$DEV" status
    python3 "$DEV" rollback
    python3 "$DEV" restore-point --expect-live "$LIVE"
    python3 "$DEV" --release-proof "$PROOF" restore-point --expect-live "$LIVE" --apply
    python3 "$DEV" rollback
    python3 "$DEV" restore-point --expect-live "$LIVE" --archive-previous "$OLD"
    python3 "$DEV" --release-proof "$PROOF" restore-point --expect-live "$LIVE" --archive-previous "$OLD" --apply
    python3 "$DEV" rollback
    python3 "$DEV" build --sha "$NEXT"
    python3 "$DEV" --release-proof "$PROOF" promote --sha "$NEXT" --apply
    python3 "$DEV" status
    python3 "$DEV" rollback

Перед архивированием dry-run должен показать `mode: live-noop` и `rollbackTo`
равным `LIVE`. Подкоманда архивирования переносит ровно прежнюю цель
отката в `<catalog>/rollback/<OLD>` переименованием в пределах файловой
системы. В этом окне `rollback --apply` возвращает `rollback_noop` без
перезапуска. Откат на предыдущую версию временно недоступен через обычный
`rollback`, архив сохраняет её байты. Если promote не состоялся, проверьте
текущее состояние и сохраните архив для восстановления. После успешного
promote dry-run должен показать обычный откат `NEXT → LIVE`. Проводите live
проверки при работающем keeper и отпускайте свою lease после приёмки.
