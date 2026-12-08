# RUNBOOK-1: первая выкладка Rust-хердера на server-100

Дата подготовки: 2026-12-06. Контур: `/home/roomhacker/agents-projects/agent-herder`, `main`, только чтение боевого состояния.

## Зафиксированное исходное состояние

- Checkout: `main`, `HEAD=0debed6549c304266c27701459d65fe2c958e90f`; рабочее дерево чистое, локальный `main` опережает `origin/main` на 13 коммитов. При выкладке SHA нужно заново вычислить после заморозки main.
- Юнит — **user-unit** `agent-herder.service`, не system-wide: `systemctl --user show/cat/status`.
- `ActiveState=active`, `SubState=running`, `MainPID=1426749`, listener `127.0.0.1:18787`.
- Процесс: `/home/roomhacker/agents-projects/.fleet-candidate/releases/6d6386d5fb16f55871f02409c7703ae7c131298f/herder-http`.
- SHA-256 текущего бинарника: `0d17ef8a0144e925320faef64b187036731a693e6ee8bd24c77db8e59cf43a1d`.
- `/home/roomhacker/agents-projects/.fleet-candidate/current` указывает на release `6d6386d5fb16f55871f02409c7703ae7c131298f`; `node-config.json` подтверждает тот же `sourceSha`, порт и unit.
- Текущий `zzzz-rust-runtime.conf` содержит три owner-профиля, `--public-origin https://agent.bezrabotnyi.com`, но не содержит `--auth-config`.
- `/home/roomhacker/.config/agent-herder/auth-none.json` существует, безопасное чтение показало только `mode=none`.
- Каталога release для текущего `HEAD=0debed...` пока нет; его создаёт будущий шаг `build`.

Исходные проверки выполнялись через `systemctl --user status/show/cat`, `/proc/1426749`, `ss`, `sha256sum` и безопасное чтение JSON-полей. Боевое состояние не изменялось.

## Что делает rollout

`deploy/fleet/rollout-rust-http.py`:

1. Проверяет полный lowercase SHA, release-каталог, `rust-runtime.json` и SHA бинарника.
2. В apply-режиме проверяет текущий `node-config.json`, что `previous_sha` всё ещё установлен, и что новый candidate является потомком предыдущей ревизии. Затем проверяет `ReleaseGate` по `--release-proof`.
3. Генерирует drop-in ровно вида `[Service]`, `ExecStartPre=`, `ExecStart=`, новый `ExecStart=...`.
4. Сохраняет rollback-снимок в `.fleet-candidate/rollback/<previous>-before-<new[:8]>/`: `node-config.json`, прежний `zzzz-rust-runtime.conf`, `current-target`.
5. Записывает новый drop-in, `node-config.json` и атомарно переключает `.fleet-candidate/current`, делает `systemctl --user daemon-reload`, затем выполняет restart-команду.
6. В течение 30 секунд ждёт новую активную генерацию именно с новым бинарником и локальный MCP readiness `tools/list`; при успехе пишет `ci-receipts/<new>.rust.json`.
7. При исключении сравнивает состояние с допустимыми old/new снимками, восстанавливает старый drop-in, `node-config.json`, `current`, делает `daemon-reload` и повторный restart. Этот аварийный откат — best effort; после него всё равно обязательна независимая проверка.

Первая запись в каталог rollback — уже изменение release-каталога. Первая замена боевой конфигурации — запись нового drop-in; точка фактического прерывания старого процесса — `systemctl --user restart agent-herder.service`. До restart старый процесс не затронут. После restart возврат выполняется только штатным `rollback` с сохранённым снимком.

Новая версия с `https` автоматически включает встроенный OAuth, если `--auth-config` не задан. Поэтому в этой выкладке `--auth-config /home/roomhacker/.config/agent-herder/auth-none.json` обязателен: он передаёт `{"mode":"none"}` и оставляет локальную дверь без OAuth-замка.

## Preview, выполненный сейчас

Встроенный preview существует: отсутствие `--apply` проверяется до открытия `ReleaseGate` и до вызовов записи/systemd. Я запустил его один раз с `python3 -B`, чтобы не создавать `__pycache__` в checkout:

```sh
cd /home/roomhacker/agents-projects/agent-herder && python3 -B deploy/fleet/rollout-rust-http.py \
  --release-proof /dev/null \
  --fleet-dir /home/roomhacker/agents-projects/.fleet-candidate \
  --unit agent-herder.service \
  --sha 0debed6549c304266c27701459d65fe2c958e90f \
  --previous-sha 6d6386d5fb16f55871f02409c7703ae7c131298f \
  --port 18787 \
  --public-origin https://agent.bezrabotnyi.com \
  --auth-config /home/roomhacker/.config/agent-herder/auth-none.json \
  --trusted-owner-profile /home/roomhacker/herder-artifacts/installed-v1/herder-owner-home/authority/profile-process-leases-native-3b1169868914-d16539f44e0e9f35af4f.json \
  --trusted-owner-profile /home/roomhacker/herder-artifacts/ci-runs/resume-browser-20261110-01a1c551/zcode-install13/herder-owner-home/authority/profile-process-leases-dbfdf4cdac41-eecbbdaaca3f87bf34c8.json \
  --trusted-owner-profile /home/roomhacker/herder-artifacts/ci-runs/resume-browser-20261110-01a1c551/browser-profile-stage/herder-owner-home/authority/profile-browser-diagnostic-a7fbc548-chatgpt.json
```

Фактический вывод:

```json
{"state": "planned", "runtime": "rust-http", "sha": "0debed6549c304266c27701459d65fe2c958e90f", "previous_sha": "6d6386d5fb16f55871f02409c7703ae7c131298f"}
```

Preview только печатает план. Он намеренно не доказывает наличие release-кандидата, release-proof, наследование SHA или доступность profile-файлов.

## Точный порядок выкладки 06.12, 05:00–06:00 МСК

Все команды ниже — операционная последовательность на server-100. До шага `promote --apply` они не меняют боевой процесс; `build` меняет только staging-каталог и state rollout, поэтому в этой сессии он не запускался.

### 1. Заморозить источник и подготовить переменные

```sh
cd /home/roomhacker/agents-projects/agent-herder && \
  NEW_SHA="$(git rev-parse HEAD)" && \
  PREVIOUS_SHA="6d6386d5fb16f55871f02409c7703ae7c131298f" && \
  RELEASE_PROOF="/home/roomhacker/.local/state/agent-herder/release-proofs/agent-herder-main-${NEW_SHA}.proof.json" && \
  test "$NEW_SHA" = "0debed6549c304266c27701459d65fe2c958e90f" && \
  test "$(jq -r .sourceSha /home/roomhacker/agents-projects/.fleet-candidate/node-config.json)" = "$PREVIOUS_SHA" && \
  test "$(jq -r .mode /home/roomhacker/.config/agent-herder/auth-none.json)" = none && \
  printf 'NEW_SHA=%s\nPREVIOUS_SHA=%s\nRELEASE_PROOF=%s\n' "$NEW_SHA" "$PREVIOUS_SHA" "$RELEASE_PROOF"
```

Если main изменился, старый candidate/proof не использовать: пересобрать, получить новый proof для нового полного SHA и повторить preflight.

Профиль для callback нужно будет добавить как `OPENCODE_PROFILE` после подтверждения A1; это не существующий dev-путь:

```sh
OPENCODE_PROFILE=/absolute/path/to/production-opencode-owner-profile.json
```

### 2. Собрать release-бинарник из зафиксированного main

```sh
cd /home/roomhacker/agents-projects/agent-herder && \
  cargo build --locked --release --manifest-path crates/herder-http/Cargo.toml
```

Успех — `cargo` завершился с кодом 0, а файл существует:

```sh
cd /home/roomhacker/agents-projects/agent-herder && \
  test -x crates/herder-http/target/release/herder-http && \
  sha256sum crates/herder-http/target/release/herder-http
```

### 3. Сформировать immutable candidate и проверить green

```sh
cd /home/roomhacker/agents-projects/agent-herder && \
  python3 -B deploy/fleet/dev-release.py \
    --catalog /home/roomhacker/agents-projects/.fleet-candidate \
    --rust-binary /home/roomhacker/agents-projects/agent-herder/crates/herder-http/target/release/herder-http \
    build --sha "$NEW_SHA"
```

Успех wrapper печатает JSON с `state=green`, `label=build`, `returncode=0`, путём state-log и последними строками manifest. Сам `build-rust-http.py` записывает `releases/$NEW_SHA/herder-http` и `rust-runtime.json` с `runtime=rust-http`, `source_sha=$NEW_SHA`, абсолютным `binary` и `binary_sha256`.

```sh
cd /home/roomhacker/agents-projects/agent-herder && \
  python3 -B deploy/fleet/dev-release.py \
    --catalog /home/roomhacker/agents-projects/.fleet-candidate \
    green --sha "$NEW_SHA" --apply
```

Успех — JSON wrapper с `state=green`, `label=green`, `returncode=0`; в tail — JSON `check-rust-http.py` с совпавшими путём, runtime, source SHA и digest.

### 4. Предупредить волну и проверить отсутствие живых потоков

Ведущих предупредить за 30 минут. Перед restart получить через MCP `session_list` и убедиться, что нет `running`, `working` или другого живого хода. Не начинать `session_create` до подтверждения свободной волны. Если есть живые потоки — окно не продолжать.

### 5. Выполнить promote с явным auth-none и четырьмя профилями

В момент выкладки `OPENCODE_PROFILE` должен быть реальным production-профилем, подтверждённым A1. Три текущих профиля передаются явно, чтобы команда не зависела от изменения defaults. Команда не должна использовать dev-профиль `/home/roomhacker/.cache/herder-parent-dev-20261205-iso/herder-owner-home/authority/profile.json`.

```sh
cd /home/roomhacker/agents-projects/agent-herder && \
  python3 -B deploy/fleet/dev-release.py \
    --catalog /home/roomhacker/agents-projects/.fleet-candidate \
    --unit agent-herder.service \
    --port 18787 \
    --public-origin https://agent.bezrabotnyi.com \
    --auth-config /home/roomhacker/.config/agent-herder/auth-none.json \
    --release-proof "$RELEASE_PROOF" \
    --restart-cmd 'systemctl --user restart agent-herder.service' \
    --trusted-owner-profile /home/roomhacker/herder-artifacts/installed-v1/herder-owner-home/authority/profile-process-leases-native-3b1169868914-d16539f44e0e9f35af4f.json \
    --trusted-owner-profile /home/roomhacker/herder-artifacts/ci-runs/resume-browser-20261110-01a1c551/zcode-install13/herder-owner-home/authority/profile-process-leases-dbfdf4cdac41-eecbbdaaca3f87bf34c8.json \
    --trusted-owner-profile /home/roomhacker/herder-artifacts/ci-runs/resume-browser-20261110-01a1c551/browser-profile-stage/herder-owner-home/authority/profile-browser-diagnostic-a7fbc548-chatgpt.json \
    --trusted-owner-profile "$OPENCODE_PROFILE" \
    promote --sha "$NEW_SHA" --apply
```

Wrapper сначала запускает green-check, затем rollout. Успех promote — JSON wrapper `state=green`, `label=promote`, `returncode=0`, log и tail; внутри rollout результат имеет `state=completed`, `runtime=rust-http`, `sha=$NEW_SHA`, новый `pid`, `invocation`, `mcpReady=true`, `binary_sha256` и путь `backup`. Если proof/lease, candidate, ancestry или current SHA не совпали, ожидается `state=failed` с безопасным кодом ошибки и без restart.

### 6. Сверить установленный процесс и журнал

```sh
cd /home/roomhacker/agents-projects/agent-herder && \
  systemctl --user show agent-herder.service --no-pager \
    -p MainPID -p InvocationID -p ActiveState -p SubState -p ExecStart -p FragmentPath -p DropInPaths && \
  MAIN_PID="$(systemctl --user show agent-herder.service --value -p MainPID)" && \
  readlink -f "/proc/$MAIN_PID/exe" && \
  sha256sum "$(readlink -f "/proc/$MAIN_PID/exe")" && \
  INVOCATION="$(systemctl --user show agent-herder.service --value -p InvocationID)" && \
  journalctl --user-unit=agent-herder.service -n 120 --no-pager -o short-iso
```

Должно быть одновременно: `ActiveState=active`, `SubState=running`, `/proc/$MAIN_PID/exe` указывает на `/home/roomhacker/agents-projects/.fleet-candidate/releases/$NEW_SHA/herder-http`, digest равен `rust-runtime.json`, listener остаётся `127.0.0.1:18787`, журнал содержит старт новой генерации без ошибки. `InvocationID` из `systemctl show` сохраняется в evidence; при необходимости журнал сужается по нему через `journalctl --user-unit=agent-herder.service INVOCATION_ID="$INVOCATION" ...`.

### 7. Проверить пользовательский MCP-сценарий без токена

Сначала стандартный handshake. При `auth-none` loopback-запрос не получает OAuth challenge:

```sh
cd /home/roomhacker/agents-projects/agent-herder && \
  curl --noproxy '*' --fail-with-body -sS -X POST http://127.0.0.1:18787/mcp \
    -H 'Content-Type: application/json' \
    -H 'Accept: application/json, text/event-stream' \
    --data '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"herder-release-acceptance","version":"1"}}}'
```

Ожидается HTTP 200 и JSON-RPC `result.protocolVersion=2025-11-25`, с `result.capabilities.tools`. Затем отправить `notifications/initialized` и `tools/list` на той же loopback-двери; список должен содержать как минимум `discover_nodes`, `session_list`, `session_create`, `deliver_message`.

Точные следующие запросы:

```sh
cd /home/roomhacker/agents-projects/agent-herder && \
  curl --noproxy '*' --fail-with-body -sS -X POST http://127.0.0.1:18787/mcp \
    -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' \
    -H 'MCP-Protocol-Version: 2025-11-25' \
    --data '{"jsonrpc":"2.0","method":"notifications/initialized"}'

cd /home/roomhacker/agents-projects/agent-herder && \
  curl --noproxy '*' --fail-with-body -sS -X POST http://127.0.0.1:18787/mcp \
    -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' \
    -H 'MCP-Protocol-Version: 2025-11-25' \
    --data '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}'
```

Для notification ожидается HTTP 202; для `tools/list` — HTTP 200 и перечисленные четыре инструмента.

Для native callback-проверки использовать 2026-07-28 sessionless wire, как в `/tmp/opencode/herder-parent/mcp.py`:

```sh
cd /home/roomhacker/agents-projects/agent-herder && \
  MCP_META='{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"herder-release-acceptance","version":"1"}}' && \
  curl --noproxy '*' --fail-with-body -sS -X POST http://127.0.0.1:18787/mcp \
    -H 'Content-Type: application/json' \
    -H 'Accept: application/json, text/event-stream' \
    -H 'MCP-Protocol-Version: 2026-07-28' \
    -H 'Mcp-Method: tools/call' -H 'Mcp-Name: session_list' \
    --data "$(jq -nc --argjson meta "$MCP_META" '{jsonrpc:"2.0",id:2,method:"tools/call",params:{_meta:$meta,name:"session_list",arguments:{}}}')"
```

Успех — JSON-RPC 200, `isError` отсутствует/false, `structuredContent.sessions` читается, `complete=true` и в списке нет живых потоков перед callback-проверкой.

### 8. Проверить create → notify_parent → OpenCode callback

Поля `OPENCODE_INSTANCE_REF` и `PARENT_NATIVE_SESSION_ID` выдаются A1 для реального OpenCode-инстанса. Не подставлять dev session ID из `/tmp/opencode/herder-parent` и не направлять тест в личный телефон или личную рабочую комнату.

```sh
cd /home/roomhacker/agents-projects/agent-herder && \
  OPENCODE_INSTANCE_REF='<A1-confirmed-opencode-instance>' && \
  PARENT_NATIVE_SESSION_ID='<A1-confirmed-parent-session>' && \
  REQUEST_KEY='herder-first-rust-release-callback-20261206' && \
  MCP_META='{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"herder-release-acceptance","version":"1"}}' && \
  curl --noproxy '*' --fail-with-body -sS -X POST http://127.0.0.1:18787/mcp \
    -H 'Content-Type: application/json' \
    -H 'Accept: application/json, text/event-stream' \
    -H 'MCP-Protocol-Version: 2026-07-28' \
    -H 'Mcp-Method: tools/call' -H 'Mcp-Name: session_create' \
    --data "$(jq -nc --argjson meta "$MCP_META" --arg instance "$OPENCODE_INSTANCE_REF" --arg parent "$PARENT_NATIVE_SESSION_ID" --arg key "$REQUEST_KEY" '{jsonrpc:"2.0",id:3,method:"tools/call",params:{_meta:$meta,name:"session_create",arguments:{instance_ref:$instance,project_ref:"/home/roomhacker/agents-projects/agent-herder",model:"<A1-confirmed-model>",prompt:"Ответь одним словом: OK",request_key:$key,on_complete:"notify_parent",sender:{hostId:"roomhacker-server-100",harness:"openchamber",nativeSessionId:$parent}}}}')"
```

Ожидаемый результат — подтверждённое admission либо task-ref с последующим query-only `tasks/get`; повторять `session_create` при потерянном ответе нельзя. Для task-ref читать `tasks/get` по тому же `taskId`, с тем же `Mcp-Name`, пока не получен конечный подтверждённый исход. При завершении хердер должен создать ровно один durable completion-outbox item с ключом `parent-callback:sha256(child,turn)` и передать callback через OpenCode binding. Приёмка A1 должна независимо подтвердить сообщение в очереди OpenCode: `POST /api/session/{id}/prompt`, metadata `agentHerderInputId`, ровно один callback и отсутствие дублей. Потерянный ответ — `reconciliation_pending` и readback по тому же ключу, не повторная отправка.

## Отличия «до → после»

| Объект | Сейчас | После promote |
|---|---|---|
| Бинарник | `releases/6d6386d5.../herder-http` | `releases/$NEW_SHA/herder-http` |
| Бинарник процесса | PID 1426749, digest `0d17ef8a...` | новый PID/generation, digest из нового manifest |
| listener | `127.0.0.1:18787` | тот же |
| web root | `/home/roomhacker/agents-projects/agent-herder/dist/web-static` | тот же |
| public origin | `https://agent.bezrabotnyi.com` | тот же |
| auth | `--auth-config` отсутствует; при HTTPS встроенный OAuth включается автоматически | добавлен `--auth-config /home/roomhacker/.config/agent-herder/auth-none.json`, mode none |
| owner profiles | три текущих профиля | те же три плюс production OpenCode profile, если A1 подтвердит его |
| systemd base unit | `/home/roomhacker/.config/systemd/user/agent-herder.service` | не меняется |
| rust drop-in | `zzzz-rust-runtime.conf` с release `6d6386d5...`, тремя профилями, без auth-config | тот же формат, но новый binary, auth-none и четвёртый profile |
| fleet state | `current -> 6d6386d5...`, `node-config.sourceSha=6d6386d5...` | `current -> $NEW_SHA`, новый binary/hash/sourceSha; старые значения в rollback snapshot |
| nginx, `/etc/hosts`, остальные drop-ins | не затрагиваются | не затрагиваются |

Если production OpenCode profile не передан явно, скрипт не находит его сам: `DEFAULT_OWNER_PROFILES` содержит только три текущих файла. В таком случае выкладка не должна считаться готовой для callback-сценария.

## OpenCode-профиль: требования и статус A1

Из `DESIGN.md` и `RECIPE.md`:

- Настройка подключения к хердеру — повторяемый аргумент systemd `--trusted-owner-profile <absolute-profile-path>`; это не `--auth-config` и не переменная окружения.
- Профиль должен быть отдельным защищённым owner-профилем с `database`, `gate`, `generation` и `owner`; для callback-нужды `owner.kind=opencode`, собственные `node`, `instance`, `principal`, `code_home`, `cwd`.
- Для native OpenCode binding профиль подключается без `ahap_script`; Rust выбирает OpenCode adapter. База и lease/state принадлежат этому процессу и не должны быть боевой базой другого инстанса.
- Callback sender имеет harness `openchamber`; хердер маршрутизирует его в binding `opencode` на том же host. OpenCode-инстанс — сервер `127.0.0.1:4095`, в документации назван профиль `opencode-noticeplace-local`; доставка идёт в `POST /api/session/{id}/prompt`, с `metadata.agentHerderInputId`.
- Dev-файл из рецепта: `/home/roomhacker/.cache/herder-parent-dev-20261205-iso/herder-owner-home/authority/profile.json`. В нём фактически `kind=codex`, `instance=codex-local`, есть `ahap_script`/`ahap_env`, а `code_home=/tmp/opencode/herder-parent/codex-home`; это изолированный dev-профиль, не production OpenCode profile и не аргумент для promote.
- Для dev-инстанса обязательны собственные `$DEV`, `$PROT`, `CODEX_HOME`, lease-dir и state; нельзя наследовать боевой daemon socket. Это доказательство изоляции dev, а не live acceptance.

**Ждёт подтверждения приёмкой A1:** точный production path профиля, его `instance`, parent native session и модель/проект тестового child; успешный callback в очередь OpenCode, один delivery receipt и readback без дубля. До этого `OPENCODE_PROFILE` остаётся unresolved, а candidate нельзя объявлять полностью готовым для notify_parent.

## Откат

Штатная команда после успешного promote:

```sh
cd /home/roomhacker/agents-projects/agent-herder && \
  python3 -B deploy/fleet/dev-release.py \
    --catalog /home/roomhacker/agents-projects/.fleet-candidate \
    --unit agent-herder.service \
    --port 18787 \
    --public-origin https://agent.bezrabotnyi.com \
    --auth-config /home/roomhacker/.config/agent-herder/auth-none.json \
    --release-proof "$RELEASE_PROOF" \
    --restart-cmd 'systemctl --user restart agent-herder.service' \
    --trusted-owner-profile /home/roomhacker/herder-artifacts/installed-v1/herder-owner-home/authority/profile-process-leases-native-3b1169868914-d16539f44e0e9f35af4f.json \
    --trusted-owner-profile /home/roomhacker/herder-artifacts/ci-runs/resume-browser-20261110-01a1c551/zcode-install13/herder-owner-home/authority/profile-process-leases-dbfdf4cdac41-eecbbdaaca3f87bf34c8.json \
    --trusted-owner-profile /home/roomhacker/herder-artifacts/ci-runs/resume-browser-20261110-01a1c551/browser-profile-stage/herder-owner-home/authority/profile-browser-diagnostic-a7fbc548-chatgpt.json \
    --trusted-owner-profile "$OPENCODE_PROFILE" \
    rollback --apply
```

`dev-release.py` читает текущий blue из `node-config.json`, receipt `ci-receipts/<blue>.rust.json` и его `backup`, затем вызывает rollout с `--rollback`. Скрипт должен вернуть:

- бинарник и `.fleet-candidate/current` на release `6d6386d5fb16f55871f02409c7703ae7c131298f`;
- старый `node-config.json` с `sourceSha=6d6386d5...` и прежним binary/hash/port/unit;
- прежний `zzzz-rust-runtime.conf` с тремя исходными профилями, без auth-config и без OpenCode profile;
- прежнюю активную генерацию после restart и локальный MCP readiness.

Профильные файлы сам rollout не изменяет и не удаляет; откат drop-in возвращает их прежний эффективный набор. Проверка:

```sh
cd /home/roomhacker/agents-projects/agent-herder && \
  readlink -f /home/roomhacker/agents-projects/.fleet-candidate/current && \
  jq '{sourceSha,runtime,binary,binarySha256,unit,port}' /home/roomhacker/agents-projects/.fleet-candidate/node-config.json && \
  MAIN_PID="$(systemctl --user show agent-herder.service --value -p MainPID)" && \
  readlink -f "/proc/$MAIN_PID/exe" && \
  sha256sum "$(readlink -f "/proc/$MAIN_PID/exe")" && \
  systemctl --user show agent-herder.service --no-pager -p MainPID -p ActiveState -p SubState -p ExecStart && \
  cmp -s /home/roomhacker/.config/systemd/user/agent-herder.service.d/zzzz-rust-runtime.conf \
    /home/roomhacker/agents-projects/.fleet-candidate/rollback/6d6386d5fb16f55871f02409c7703ae7c131298f-before-<new-prefix>/zzzz-rust-runtime.conf
```

`<new-prefix>` — первые 8 символов реально установленного нового release SHA; брать его из rollback-пути или receipt, не угадывать. После отката повторить initialize, sessions list и безопасный callback readback только если A1 разрешает повтор и исходный callback доказан отсутствующим; подтверждённый callback вслепую не повторять.

## Источники и границы

- `docs/dev-release.md:5-27`: build → green → promote/rollback, blue/green, `--apply`, ancestry, MCP readiness и полнота rollback snapshot.
- `deploy/fleet/dev-release.py:33-55,75-99,101-126,185-204`: разрешение SHA, build/green/promote/rollback, вывод wrapper и обязательный release proof для apply.
- `deploy/fleet/rollout-rust-http.py:49-58,72-107,125-181,184-202,205-315,318-348`: candidate digest, drop-in, readiness, snapshot, mutation order, automatic rollback и preview.
- `docs/rust-http-auth.md:15-43`: `mode=none` и автоматический OAuth при HTTPS без явного auth config.
- `docs/dev-instance.md:28-124`: изоляция профиля, `CODEX_HOME`, lease dir и проверки детей.
- `/tmp/opencode/herder-parent/DESIGN.md:29-78`: notify_parent, OpenCode binding, outbox/idempotency и требования к профилю.
- `/tmp/opencode/herder-parent/RECIPE.md:59-114,116-135`: dev profile format, clean environment, MCP headers и ограничения старого dev evidence.

Боевой apply, restart, rollback и любые изменения `.fleet-candidate`, systemd, nginx, `/etc/hosts` или `~/.config/agent-herder` в рамках подготовки не выполнялись.
