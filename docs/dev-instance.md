# Изолированный dev-инстанс BezHarness

Документ предназначен для первого запуска хердера из исходников. Все значения
ниже являются примером размещения. Для каждого исполнителя нужно выбрать свои
`DEV`, `PROT` и `PORT`, чтобы два dev-инстанса не делили временные файлы,
профиль, аренду или порт.

## Зачем нужна изоляция

5 декабря 2026 года dev-инстансы без изоляции увидели чужие потоки в общем
Codex daemon. Отдельная ошибка возникала у тестов без `HERDER_LEASE_DIR`: они
конкурировали с боевой арендой. Поэтому dev-контур должен запускаться с чистым
окружением, своим `CODEX_HOME`, своей директорией аренд и отдельным профилем
владельца.

`CODEX_HOME` определяет состояние и способ запуска Codex-детей. Свой каталог
не даёт им унаследовать боевую конфигурацию и сокет
`/tmp/codex-daemon-1000/0fb26fe8d550…`. Профиль и база владельца должны быть
под `~/.cache`, а не под `/tmp`: `scoped_profile.rs:812-817` отклоняет
предка, доступного на запись группе или другим пользователям, а `/tmp` имеет
режим `1777`. Временные логи и сокеты можно хранить под приватным `DEV` в
`/tmp`, но домен профиля и `state.db` — только под защищённым `PROT`.

Не останавливайте инстанс, пока его Codex-ребёнок выполняет ход. В stdio-режиме
ребёнок умирает вместе с хердером; ход останется `running`, а последующая
доставка завершится `delivery_refused`.

## Переменные и подготовка

Команды ниже являются рецептом для исполнителя. В этой задаче они не
запускались.

```sh
WT=/home/roomhacker/agents-projects/.worktrees/herder-docs-dev-20261206
DEV=/tmp/opencode/herder-dev-<name>
PROT=$HOME/.cache/herder-dev-<name>
PORT=<свободный-порт>
BIN=$WT/crates/herder-http/target/release/herder-http
BOOT=$WT/deploy/fleet/owner-bootstrap/target/release/ahap-owner-bootstrap
TS=/home/roomhacker/agents-projects/agent-herder/node_modules/typescript/lib/typescript.js

umask 077
install -d -m 700 "$DEV" "$DEV/home" "$DEV/tmp" "$DEV/codex-home" \
  "$DEV/leases" "$DEV/logs" "$DEV/scratch"
install -d -m 700 "$PROT" "$PROT/herder-owner-home"
```

Для тестов крейта сохраняйте те же ограничения ресурсов и путь к TypeScript:

```sh
cd "$WT" && \
  umask 077 && \
  export TMPDIR="$DEV/tmp" AGENT_HERDER_TYPESCRIPT_MODULE="$TS" \
    HERDER_LEASE_DIR="$DEV/leases" && \
  export PATH="$HOME/.cargo/bin:$PATH" CARGO_BUILD_JOBS=4 && \
  ulimit -v 16000000 && \
  cargo test --locked --manifest-path crates/herder/Cargo.toml <target>
```

`TMPDIR` должен указывать на приватный `"$DEV/tmp"`. Для запуска хердера
используйте `env -i` и передайте только нужные переменные, включая
`AGENT_HERDER_TYPESCRIPT_MODULE="$TS"`. Не наследуйте боевые `HOME`,
`CODEX_HOME`, `HERDER_LEASE_DIR`, `AGENT_HERDER_AUTOPILOT_STATE_DIR`,
`AHAP_CODEX_SOCKET`, ключи провайдера и пути к состоянию.

Соберите бинарники и bootstrap обычным способом после фиксации RED-проверки,
если это требуется конкретным контуром:

```sh
cd "$WT" && \
  ulimit -v 16000000 && PATH="$HOME/.cargo/bin:$PATH" CARGO_BUILD_JOBS=4 \
  cargo build --locked --release --manifest-path crates/herder-http/Cargo.toml

cd "$WT" && \
  ulimit -v 16000000 && PATH="$HOME/.cargo/bin:$PATH" CARGO_BUILD_JOBS=4 \
  cargo build --locked --release --manifest-path deploy/fleet/owner-bootstrap/Cargo.toml
```

Запустите bootstrap для `$PROT/herder-owner-home`, затем создайте профиль в
`$PROT/herder-owner-home/authority/`. Поля `database`, `gate` и `generation`
берутся из `seed.json`. В `owner` задайте только dev-значения для `principal`,
`node`, `instance`, `kind`, `executable`, `ahap_script`, `code_home` и `cwd`.
Для обычного нативного dev-профиля `code_home` указывает на собственный
`$DEV/codex-home`, а `cwd` — на `$DEV/scratch`.

В профиле dev-инстанса не должно быть ключей или секций
`codex_recovery` и `codex_autopilot`. Также не добавляйте
`AHAP_CODEX_SOCKET`, если выбран stdio-контур. Если отдельному процессу нужен
каталог автопилота, задайте собственный путь под `DEV` через
`AGENT_HERDER_AUTOPILOT_STATE_DIR`; это не разрешает добавлять recovery-ключи
в профиль. Права на `profile.json` — `0600`, на каталог профиля и его предков
— только для владельца.

## Доказательство изоляции

Проверяйте изоляцию до и сразу после каждого запуска. До запуска проверьте
имена ключей профиля и пути, не печатая их значения:

```sh
jq '{owner_keys: (.owner | keys), has_codex_recovery: has("codex_recovery"), has_codex_autopilot: has("codex_autopilot")}' \
  "$PROT/herder-owner-home/authority/profile.json"
test "$(stat -c '%a' "$PROT/herder-owner-home")" = 700
test "$(stat -c '%a' "$PROT/herder-owner-home/authority/profile.json")" = 600
```

Зафиксируйте до запуска наличие только своего сокета, если выбран отдельный
daemon, и отсутствие изменения боевого каталога `/tmp/codex-daemon-1000/`.
Не копируйте и не выводите `auth.json` или токены.

После запуска найдите PID своего `herder-http` и проверьте только его детей:

```sh
for child in $(pgrep -P <herder-pid>); do
  tr '\0' ' ' <"/proc/$child/cmdline"; printf '\n'
  tr '\0' '\n' <"/proc/$child/environ" | grep -E '^(CODEX_HOME|AHAP_CODEX_SOCKET)='
done
```

Для stdio-контура ожидается `codex app-server --stdio` и
`CODEX_HOME=$DEV/codex-home`; `AHAP_CODEX_SOCKET` отсутствует. Для отдельного
daemon ожидается только сокет под `$DEV`, а не новый сокет в
`/tmp/codex-daemon-1000/`. Сверьте также, что процесс слушает выбранный
`127.0.0.1:$PORT`, а боевой порт и боевой процесс не менялись. Эти проверки
нужно сохранить в журнале dev-контура до и после запуска.

## MCP-вызовы

Для HTTP MCP используйте `POST http://127.0.0.1:$PORT/mcp`. Каждый запрос
передаёт как минимум:

```text
Content-Type: application/json
Accept: application/json, text/event-stream
Mcp-Method: <JSON-RPC method>
Mcp-Name: <tool name or task id>
```

В `params._meta` передайте:

```json
{
  "io.modelcontextprotocol/protocolVersion": "2026-07-28",
  "io.modelcontextprotocol/clientCapabilities": {},
  "io.modelcontextprotocol/clientInfo": {"name": "<dev-client>", "version": "1"}
}
```

Для операций, которые возвращают task, объявите расширение
`io.modelcontextprotocol/tasks` в `clientCapabilities.extensions` и опрашивайте
`tasks/get`, передавая тот же `taskId` в `Mcp-Name`. Не подставляйте реальные
токены или значения конфигов в probe-скрипты.

## Owner request admission canary

`owner.request_limit` in a trusted owner profile defaults to 8; the process-wide
`HERDER_OWNER_REQUEST_LIMIT` overrides it. `owner.session_list_node_slots` sets
the per-node panel session-list limit (default 4), overridden by
`HERDER_SESSION_LIST_NODE_SLOTS`. Configure the same value for profiles on the
same node. Both limits are clamped to
1–64; empty, invalid, or zero values fall back to the applicable default (the
profile value for an invalid owner environment override). The separate shared
node limit stays at 8, so raising either limit cannot increase total node
concurrency beyond that limit. Restart is required to apply changes. The journal's
`herder_owner_admission` start/end events correlate by process and opaque
request number. They contain method, owner, principal, timestamp/elapsed time
and end reason only. A start without an end in the current process normally
still holds capacity; a caller timeout alone does not release it. Lines are
dropped while the journal does not accept them, so if other lines are missing
around that time, a missing end proves nothing.

In a private HTTP fixture, set one Codex owner to a limit of 1 and hold an
authorized native read at the fixture adapter. Send one `session_create` with
an isolated prompt, `on_complete: "none"`, and a fresh stable `request_key`.
It should promptly return a queued task. A duplicate attaches to that task.
Release the read, use `tasks/get` on the original task, and verify one native
thread start, one first-turn receipt, and both admission leases returned.
Exact registry `session_resolve` should still work while the Codex owner is
saturated. A queue ticket survives a client disconnect; a BezHarness restart never
replays it. Reconcile interrupted or UNKNOWN receipts before considering a retry.

For deployment acceptance, use only a separately authorized disposable Codex
target and natural concurrent traffic. Keep the existing node cap and auth mode.
Read the receipt before considering another request; never simulate pressure on
production or repeat an uncertain create. A scoped STOP still routes to its
registered owner. Saturated native Codex/OpenCode owners can persist the scoped
hold without issuing a native interrupt. A later exact stop can use the normal
interrupt path once capacity returns.

## Четыре рецепта в одном формате

Все четыре записи прочитаны: `/tmp/opencode/herder-admission/DEV-RECIPE.md`,
`/tmp/opencode/herder-parent/RECIPE.md`,
`/tmp/opencode/herder-workflow/STATE.md` и
`/tmp/opencode/herder-door/STATE.md`. Их общая форма ниже одинаковая: рабочее
дерево → каталоги → профиль → запуск → MCP → остановка.

### Контур admission

| Поле | Значение из рецепта |
| --- | --- |
| Рабочее дерево и непостоянные данные | `$W` из рецепта; `$R=/tmp/opencode/herder-admission`, `$D=$R/dev` |
| Защищённый домен | `$P=/home/roomhacker/.cache/opencode-herder-admission-20261205` |
| Порт хердера | `127.0.0.1:18875` |
| Дополнительный порт | локальное реле `127.0.0.1:18899` |
| Где лежат данные | `$D/codex-home`, `$D/cwd`, `$D/leases`, `$D/autopilot`, `$D/logs`, `$D/stub`; профиль и `state.db` под `$P` |
| Как вызвать MCP | `$R/tools/mcp_call.py`: `discover`, `create`, `session`; для задач — `tasks/get` с расширением tasks; отдельные `codex_rpc.py` и `codex_seq.py` говорят с `$D/daemon.sock` |
| Как остановить | Остановить только PID хердера, daemon и relay из `$D/pids`; дождаться окончания хода до остановки |

Это единственный из четырёх рецептов с отдельным Codex daemon: сначала
поднимаются relay и `codex app-server` на `$D/daemon.sock`, затем хердер.
Профиль содержит `AHAP_CODEX_SOCKET` и в исходной записи использует
`codex_recovery`/`codex_autopilot`; это специальный admission-контур, а не
безопасный baseline для нового dev-инстанса. Не переносите из него эти ключи
в обычный профиль. Временная авторизация передаётся только через уже
поддержанный механизм и после работы удаляется; значение секрета в документ
не записывается.

### Контур parent

| Поле | Значение из рецепта |
| --- | --- |
| Рабочее дерево и непостоянные данные | `$WT` из рецепта; `$DEV=/tmp/opencode/herder-parent` |
| Защищённый домен | `$PROT=/home/roomhacker/.cache/herder-parent-dev-20261205-iso` |
| Порт хердера | `127.0.0.1:18799` |
| Где лежат данные | `$DEV/home`, `$DEV/tmp`, `$DEV/scratch`, `$DEV/autopilot`, `$DEV/leases`, `$DEV/logs`, `$DEV/codex-home`; профиль и `state.db` под `$PROT` |
| Как вызвать MCP | `$DEV/mcp.py` через `POST /mcp`; обязательны `Mcp-Method`, `Mcp-Name` и `_meta`; `tools/list`, `models`, `create`, затем `tasks/get` при task-ответе |
| Как остановить | `kill -INT <herder-pid>` после завершения хода; проверка только своих процессов и порта |

Parent запускает собственного `codex app-server --stdio` через профиль без
`AHAP_CODEX_SOCKET`; наследование очищается `env -i`. В исходном рецепте
отдельно проверяются дети, их `CODEX_HOME` и отсутствие нового сокета в
боевом каталоге. Ответ модели в изолированном доме там оставался непроверенным
из-за ранней остановки, поэтому успешный `create` не равен подтверждённому
ответу модели.

### Контур workflow

| Поле | Значение из state-рецепта |
| --- | --- |
| Рабочее дерево и непостоянные данные | `$worktree` из state; `$DEV=/tmp/opencode/herder-workflow/dev`, target и probes рядом с `$R=/tmp/opencode/herder-workflow` |
| Защищённый домен | `/home/roomhacker/.cache/herder-workflow-dev-20261205`; в state использована ссылка на `$DEV/home` |
| Порт хердера | `127.0.0.1:18957` |
| Где лежат данные | `$DEV/codex-home`, `$DEV/home`, `$DEV/leases`; authority и `state.db` под защищённым доменом; evidence в `$R/evidence` |
| Как вызвать MCP | `$R/mcp_call.py PORT TOOL [JSON]` или `TOOL --list`; `_meta` содержит `protocolVersion=2026-07-28`, плюс `Mcp-Method` и `Mcp-Name` |
| Как остановить | `kill -INT <herder-http-pid>`, затем проверить `ss -ltn | grep 18957` и отсутствие его детей |

Workflow — debug-контур и единственный рецепт, где явно задан
`AGENT_HERDER_TYPESCRIPT_MODULE` на `typescript.js` основного checkout. В его
профиле нет `ahap_env`, `codex_recovery` и `codex_autopilot`; Codex-дети
получают собственный `CODEX_HOME` через `connection.rs`. Relay для workflow в
рецепте не настроен, поэтому вызов workflow, требующий `gptadmin`, там не
доказывает рабочий relay.

### Контур door

| Поле | Значение из state-рецепта |
| --- | --- |
| Рабочее дерево и непостоянные данные | worktree `herder-door-20261205`; probe и запуск — в `scratch/`; сохранённый бинарник `build/herder-http-a3f0efc1` |
| Защищённый домен | Используется dev-хранилище OAuth и отдельные пути из `scratch/start-dev-herder*.sh`; не заменять их боевыми путями |
| Порт хердера | `127.0.0.1:18961` |
| Где лежат данные | `scratch/`, `scratch/oc/`, `dev/oauth.json`, логи и evidence из state; конкретные пути брать из start-скрипта |
| Как вызвать MCP | `scratch/door_probe.py`, `codex_mcp_status.py`, `oauth_probe.py`; для HTTP-проверки сохранять `Mcp-Method`, `Mcp-Name`, `_meta.protocolVersion=2026-07-28` |
| Как остановить | Остановить только свои PID из start-скрипта; убедиться, что `18961` свободен и боевой `MainPID` не менялся |

Door проверяет две формы: открытую HTTP-дверь
`scratch/start-dev-herder.sh` и HTTPS-дверь с замком
`scratch/start-dev-herder-locked.sh`, где OAuth state хранится в
`dev/oauth.json`. После изменения main явный `--auth-config` управляет
включением встроенного OAuth; путь должен быть абсолютным. Этот контур
проверяет границу HTTP/OAuth и wire-совместимость, а не восстановление Codex
хода. Реальные SSO-cookie и авторизацию через живой провайдер в dev не
подставляйте.

Открытая дверь относится к MCP. Встроенная HTTP-панель проверяет SSO-cookie
владельца на маршрутах workflow даже при отключённом MCP OAuth: запрос к
`/api/workflows` без cookie возвращает `401 owner_sso_required`. Для проверки
редактора используйте изолированный тестовый маршрут с тестовым владельцем.

## Что dev-инстанс не доказывает

Некоторые свойства намеренно принимаются другой проверкой:

* **Согласие через живой SSO.** Изолированный dev не является доказательством
  согласия в настоящем IdP: не копируйте SSO-cookie и не подключайте боевой
  callback. Принимайте границу по ответу `owner_sso_required`, locked-dev
  probe, корректному challenge и отказу без токена. Живое согласие проверяет
  владелец в отдельном разрешённом контуре.
* **Автоматическое продолжение.** Остановка stdio-инстанса уничтожает
  ребёнка, поэтому dev-запуск не доказывает auto-resume. Принимайте это по
  наличию/отсутствию профильных ключей, unit/fixture-проверкам восстановления
  и отдельной изолированной приёмке с сохранённым Codex state. Не выдавайте
  оборванный ход за успешное продолжение.
* **Занятый читатель на настоящем Codex.** Нельзя занимать или читать боевую
  Codex-сессию ради dev-проверки. Принимайте конкурентный сценарий на
  изолированном Codex-ребёнке, fake provider или fixture с теми же lease/read
  барьерами; дополнительно проверяйте отсутствие изменений в боевом сокете,
  `CODEX_HOME` и `HERDER_LEASE_DIR`.

Такой результат должен быть помечен как dev/candidate proof. Он не заменяет
проверку установленного процесса и реального consumer readback.
