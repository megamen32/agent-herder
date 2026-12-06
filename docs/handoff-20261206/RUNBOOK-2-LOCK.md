# Agent Herder: включение OAuth-замка на бою

Документ составлен по read-only проверке 06.12.2026. Во время проверки не выполнялись выдача токена, выкладка, рестарт, reload nginx и изменения конфигов.

## Зафиксированное состояние

- Канонический checkout: `/home/roomhacker/agents-projects/agent-herder`.
- Боевой процесс — user unit `agent-herder.service`, `MainPID=1426749`, порт `127.0.0.1:18787`. Системный manager unit не содержит; проверять нужно через `systemctl --user`.
- Сейчас запущен релиз `/home/roomhacker/agents-projects/.fleet-candidate/releases/6d6386d5fb16f55871f02409c7703ae7c131298f/herder-http`, `--public-origin https://agent.bezrabotnyi.com`, без `--auth-config`.
- В текущем процессе три `--trusted-owner-profile`; их нужно сохранить при выдаче токена и в новом запуске:

  `/home/roomhacker/herder-artifacts/installed-v1/herder-owner-home/authority/profile-process-leases-native-3b1169868914-d16539f44e0e9f35af4f.json`

  `/home/roomhacker/herder-artifacts/ci-runs/resume-browser-20261110-01a1c551/zcode-install13/herder-owner-home/authority/profile-process-leases-dbfdf4cdac41-eecbbdaaca3f87bf34c8.json`

  `/home/roomhacker/herder-artifacts/ci-runs/resume-browser-20261110-01a1c551/browser-profile-stage/herder-owner-home/authority/profile-browser-diagnostic-a7fbc548-chatgpt.json`

- `AGENT_HERDER_OAUTH_STATE` в текущем unit не задан; эффективное состояние OAuth будет `/home/roomhacker/.agent-herder/oauth.json`. Сейчас этого файла нет. `/home/roomhacker/.config/agent-herder/auth-none.json` существует, режим в нём `none`, права `0600`.
- `/etc/hosts` уже направляет `agent.bezrabotnyi.com` на `192.168.2.100`. Это не менять.
- До снятия nginx-заглушки внешний запрос с `server-44` даёт `403`; локальный запрос без токена сейчас даёт `200` на `tools/list`. После lock это должно стать `401` и `200` с токеном.
- `/tmp/opencode/herder-release/RUNBOOK-1.md` теперь существует и является источником истины для build/green/первой safe-mode выкладки и штатного release rollback. Этот документ не повторяет его команды и описывает только подготовку токена, lock-переход, внешний OAuth и nginx.

## Критическая проверка артефакта

Ветка `fix/herder-lock-20261206` сейчас указывает на `7926d518`, merge-голову. В ней есть условие `!auth_config_supplied`: явный `--auth-config {"mode":"none"}` оставляет дверь закрытой. Сам коммит `45c1cb05` без merge этого условия не содержит и при HTTPS-origin снова включит OAuth. До любой выкладки проверить исходник и остановиться при отсутствии guard:

```sh
cd /home/roomhacker/agents-projects/agent-herder && \
git show fix/herder-lock-20261206:crates/herder-http/src/main.rs | \
rg -n -C 3 'auth_config_supplied|!auth_config_supplied'
```

Успех: виден `auth_config_supplied = config.is_some()` и условие `!auth_config_supplied`. Если виден только `45c1cb05`-вариант без этого условия, артефакт не выкатывать; сначала собрать effective merge-голову.

## Кто использует боевой `/mcp`

### OpenCode на server-100

Файл: `/home/roomhacker/.config/opencode/opencode.json`.

Текущая запись `mcp.servers.agent-herder`:

- `type`: `remote`;
- `url`: `https://agent.bezrabotnyi.com/mcp`;
- `disabled`: `false`;
- `oauth.callback_port` и `oauth.redirect_uri` заданы;
- `headers` сейчас отсутствует.

Это OAuth-capable путь. После lock OpenCode получит `401` с `WWW-Authenticate`, обнаружит RFC 9728 metadata и начнёт OAuth. До этого нужно удостовериться, что nginx уже пропускает внешние OAuth endpoints и что хозяин готов пройти SSO. Гарантированный способ перечитать конфиг — рестарт OpenCode; новая сессия или явное переподключение MCP подходят только если конкретная версия действительно перечитывает server config.

Два старых backup-файла рядом показывают прежние варианты: локальный `http://127.0.0.1:18787/mcp` и `headers.Authorization` с `oauth: false`. Это исторические копии, их не восстанавливать и значения из них не переносить вслепую.

### Codex на server-100

Файл: `/home/roomhacker/.codex/config.toml`, секция `[mcp_servers.agent-herder]`.

Текущий путь — `streamable_http` по `https://agent.bezrabotnyi.com/mcp`; `bearer_token_env_var` и `http_headers` не заданы. `codex mcp get agent-herder` подтверждает OAuth-команду `codex mcp login`. Поэтому этот HTTP MCP-путь после lock будет ждать OAuth login или bearer configuration.

Отдельный бинарь `herder_native_stdio` (`crates/herder/src/bin/herder_native_stdio.rs`) — stdio-вход самого Herder для owner/native workflows. Он не использует публичный HTTPS `/mcp` и не получает bearer из `[mcp_servers.agent-herder]`. Активного процесса с именем `herder_native_stdio` в read-only снимке не обнаружено; внутренние Codex app-server proxy были дочерними процессами боевого Herder. Lock `/mcp` их сетевой путь не меняет, но любой рестарт Herder оборвёт открытые in-process подключения и потребует штатного reconnect.

### Плагин, cron, watchdog и Notice Place

- Активного `/home/roomhacker/.config/opencode/plugins/agent-herder-autopilot.js` нет.
- Отключённая копия `/home/roomhacker/.config/opencode/disabled-agent-herder-hooks/owner-20261023/agent-herder-autopilot.js` обращается к `http://127.0.0.1:18787` и `/api/...`, а не к `/mcp`. В effective OAuth-режиме gate применяется только к точному `/mcp`, поэтому этот путь lock не ломает.
- В просмотренных operational-конфигах cron, `service-crash-watch` и Notice Place нет прямого вызова `https://agent.bezrabotnyi.com/mcp`. Привязки Notice Place находятся внутри env/drop-in боевого Herder; это не клиентский MCP `/mcp`. Аварии и recovery по-прежнему идут через Notice Place, отдельный прямой Telegram-канал не добавлять.
- Внешние клиенты хозяина — ChatGPT connector и клиенты Codex/OpenCode с других машин — не имеют локального конфига на server-100. Их общий признак: после снятия nginx-заглушки они должны увидеть `401` с challenge. ChatGPT использует HTTPS redirect `https://chatgpt.com/connector_platform_oauth_redirect`; Codex/OpenCode/Claude могут использовать loopback HTTPS/HTTP redirect, причём HTTP разрешён только для `127.0.0.1`, `localhost` и IPv6 loopback.

## Точная команда выдачи локального токена

Команду выполнять только после того, как новый lock-capable бинарь уже собран и его путь подтверждён release receipt. Удобный стабильный путь — текущий symlink `.fleet-candidate/current`; перед командой он должен указывать на новый lock-релиз, а не на старый `6d6386d5...`.

Предварительная read-only проверка:

```sh
readlink -f /home/roomhacker/agents-projects/.fleet-candidate/current/herder-http
```

Затем, в момент подготовки lock-перехода, полная команда:

```sh
/home/roomhacker/agents-projects/.fleet-candidate/current/herder-http \
  --trusted-owner-profile /home/roomhacker/herder-artifacts/installed-v1/herder-owner-home/authority/profile-process-leases-native-3b1169868914-d16539f44e0e9f35af4f.json \
  --trusted-owner-profile /home/roomhacker/herder-artifacts/ci-runs/resume-browser-20261110-01a1c551/zcode-install13/herder-owner-home/authority/profile-process-leases-dbfdf4cdac41-eecbbdaaca3f87bf34c8.json \
  --trusted-owner-profile /home/roomhacker/herder-artifacts/ci-runs/resume-browser-20261110-01a1c551/browser-profile-stage/herder-owner-home/authority/profile-browser-diagnostic-a7fbc548-chatgpt.json \
  --public-origin https://agent.bezrabotnyi.com \
  --issue-oauth-token /home/roomhacker/.config/agent-herder/mcp-token
```

Команда сама использует `127.0.0.1:0`, открывает профили, загружает `/home/roomhacker/.agent-herder/oauth.json`, создаёт новый grant с `agent-herder:owner`, пишет только hash-backed state и файл токена `0600`, затем завершается. Ожидаемый stdout:

```text
OAuth token written to /home/roomhacker/.config/agent-herder/mcp-token
```

Значение токена не печатать, не класть в shell history, логи, git или отчёт. `--auth-config` к этой команде не добавлять: исходник явно отвергает их совместное использование. Если файл назначения уже существует, команда откажется через `create_new`; файл не удалять и не перевыпускать вслепую — сначала проверить receipt и реальное состояние клиента.

Если после выполнения RUNBOOK-1 в боевую строку добавлен подтверждённый production OpenCode profile, добавить к команде тот же `--trusted-owner-profile <absolute-production-path>`. Dev-профиль `/home/roomhacker/.cache/herder-parent-dev-20261205-iso/herder-owner-home/authority/profile.json` для этого не использовать.

Состояние OAuth — отдельный JSON store с `clients`, `transactions`, `codes`, `grants`, `access`, `refresh`. В `45c1cb05`/effective merge нет миграции SQLite или owner DB при `--issue-oauth-token`; sidecar слушает случайный loopback-порт, а не `18787`. Но межпроцессной блокировки этого JSON store в коде нет. Поэтому не запускать sidecar одновременно с активной OAuth-регистрацией/consent; после успешной записи сразу выполнять planned restart. Текущий store отсутствует, поэтому до первой выдачи нет старого состояния, которое нужно переносить.

## Куда подставлять токен клиентам без OAuth

Операцию выполнять на закрытом подготовительном этапе; этот аудит её не выполнял.

| Клиент | Конфиг и поле | Что будет без него | Когда перечитывается |
|---|---|---|---|
| OpenCode | `/home/roomhacker/.config/opencode/opencode.json`, `mcp.servers.agent-herder.headers.Authorization` со значением `Bearer <содержимое файла>` | `401` на initialize/tools и reconnect | безопасно считать обязательным рестарт OpenCode; новая сессия/reconnect — только после проверки конкретного клиента |
| Codex HTTP MCP | `/home/roomhacker/.codex/config.toml`, `[mcp_servers.agent-herder.http_headers] Authorization = "Bearer <содержимое файла>"` | MCP startup/auth error | рестарт Codex app-server или reconnect MCP; не полагаться на уже запущенный app-server |
| Codex HTTP MCP, предпочтительно | там же `bearer_token_env_var = "AGENT_HERDER_MCP_TOKEN"`, значение env читается из защищённого файла/секретного launcher | то же | новый app-server/reconnect после обновления env |
| Herder `herder_native_stdio` | отдельный stdio launcher/owner profile, не `mcp_servers.agent-herder` | HTTP lock его не затрагивает | обычный lifecycle native stdio; после рестарта Herder соединение создаётся заново |

В конфигурации не хранить токен в открытом виде, если клиент умеет `bearer_token_env_var` или file-backed header helper. В OpenCode текущая active-запись уже имеет OAuth-поля; для неё сначала предпочтительна OAuth-регистрация, а bearer header — только для клиента/версии без OAuth.

## Порядок переключения

1. Выполнить read-only preflight из RUNBOOK-1 и проверить effective commit, release manifest, `--auth-config` guard и полный список owner profiles; если guard отсутствует, остановиться.
2. Выбрать один из двух путей: для минимального окна — staged lock-релиз, token pre-issue и одна lock-промоция; если уже выполнена safe-mode выкладка по RUNBOOK-1, для lock нужен отдельный новый release SHA или одобренный pipeline toggle, потому что тот же SHA второй раз запрещён.
3. До lock-рестарта, новым бинарём из staged/current release, выполнить команду `--issue-oauth-token` выше; получить ровно строку `OAuth token written ...`, не выводя значение.
4. Подставить токен в подготовленные OpenCode/Codex конфиги или завершить OAuth login; убедиться, что клиент перечитает конфиг после рестарта.
5. Оставить nginx-заглушку на месте и промотировать lock-релиз **без** `--auth-config`; так HTTPS-origin включает OAuth только на точном `/mcp`.
6. После restart проверить user unit, PID/ExecStart и локально: без bearer `401` с точным `WWW-Authenticate`, с bearer `tools/list=200`.
7. Только после локального зелёного readback удалить из `location = /mcp` строки `deny 192.168.2.1`, оба `allow` loopback/CIDR, `deny all`; оставить `auth_request off`, `proxy_set_header Authorization $http_authorization` и proxy timeouts.
8. Выполнить `nginx -t` и reload nginx; с `server-44` проверить внешний `401` + challenge, затем хозяин завершает OAuth browser flow.
9. Проверить внешний клиент и одну локальную OpenCode/Codex сессию через реальный `tools/list`; только это является business proof.

Каноническая команда промоции lock-релиза имеет вид (динамичны только release SHA и путь к выданному release proof):

```sh
cd /home/roomhacker/agents-projects/agent-herder && \
python3 deploy/fleet/dev-release.py \
  --catalog /home/roomhacker/agents-projects/.fleet-candidate \
  --release-proof /ABSOLUTE/PATH/TO/RELEASE_PROOF \
  --public-origin https://agent.bezrabotnyi.com \
  promote --sha LOCK_RELEASE_SHA --apply
```

Не добавлять `--auth-config` в эту lock-промоцию. Если задача требует сначала safe-mode deployment, его команда должна иметь абсолютный путь `--auth-config /home/roomhacker/.config/agent-herder/auth-none.json`; ожидаемый локальный readback тогда `200` без bearer. Нельзя считать safe-mode deployment включением lock.

## Проверки и ожидаемые ответы

Проверка unit после будущей выкладки:

```sh
systemctl --user status agent-herder.service --no-pager
systemctl --user show agent-herder.service -p MainPID -p ExecStart -p FragmentPath -p DropInPaths -p EnvironmentFiles --no-pager
systemctl --user cat agent-herder.service --no-pager
```

Успех: `Active: active (running)`, новый `MainPID`, `ExecStart` указывает на новый release; в lock-запуске нет `--auth-config`. При старом PID, старом бинаре или другой строке запуска прекратить внешний шаг и вернуть release через canonical rollback.

Локальный no-token probe печатает только статус и challenge:

```sh
python3 - <<'PY'
import json, urllib.error, urllib.request
req = urllib.request.Request(
    'https://agent.bezrabotnyi.com/mcp',
    data=json.dumps({'jsonrpc':'2.0','id':1,'method':'tools/list','params':{}}).encode(),
    headers={'Content-Type':'application/json','Accept':'application/json, text/event-stream'},
    method='POST',
)
try:
    with urllib.request.urlopen(req, timeout=10) as r:
        print('status=', r.status)
        print('www-authenticate=', r.headers.get('WWW-Authenticate','<absent>'))
except urllib.error.HTTPError as e:
    print('status=', e.code)
    print('www-authenticate=', e.headers.get('WWW-Authenticate','<absent>'))
PY
```

Успех после lock и до снятия ACL: `status=401`, challenge содержит `resource_metadata="https://agent.bezrabotnyi.com/.well-known/oauth-protected-resource/mcp"`. `403` означает, что nginx-заглушка ещё действует или запрос запрещён upstream policy; `200` без bearer означает, что lock не включён.

Проверка с bearer должна читать файл в памяти и печатать только код/число инструментов; не использовать `curl -H` с раскрытым значением в журнале. Для внешнего контура:

```sh
ssh -o BatchMode=yes server-44 \
  'curl -ksS --max-time 10 -D - -o /dev/null https://agent.bezrabotnyi.com/mcp' | \
  awk 'BEGIN{IGNORECASE=1} /^HTTP\// || /^WWW-Authenticate:/ {print}'
```

До удаления ACL ожидается `403`; после удаления ACL и при отсутствии bearer — `401` с тем же challenge. После внешнего OAuth client bearer должен получать `200` на `tools/list`.

## Что нужно от хозяина

1. До ночного окна — подтвердить, что токен для каждого локального клиента выдан и конфиг будет перечитан после рестарта; значения токенов в чат не передавать.
2. В начале OAuth browser flow — один раз войти в SSO хозяина в браузере для `agent.bezrabotnyi.com` и принять consent. Точный момент: после того как клиент получил первый `401` challenge, зарегистрировал redirect и открыл `/oauth/authorize`; до отправки authorize/consent backend проверяет Cookie через `http://127.0.0.1:18991/check`.
3. После локального readback — разрешить открытие внешнего `/mcp` снятием nginx ACL в согласованном окне. До этого внешняя проверка должна оставаться `403`.
4. Если OAuth login клиента не проходит, передать только статус, URL/этап и заголовок challenge без Cookie, Authorization или токенов.

## Откат

### Канонический rollback release

Если новый процесс не поднялся, не совпал PID/ExecStart, `mcp_ready` истёк или live consumer не получил инструменты:

```sh
cd /home/roomhacker/agents-projects/agent-herder && \
python3 deploy/fleet/dev-release.py \
  --catalog /home/roomhacker/agents-projects/.fleet-candidate \
  --release-proof /ABSOLUTE/PATH/TO/RELEASE_PROOF \
  rollback --apply
```

Ожидается JSON receipt `state=completed` для rollback и восстановление сохранённых `node-config`, `zzzz-rust-runtime.conf` и `current-target`. После этого повторить unit readback и реальный local `tools/list`. Не удалять releases или drop-ins вручную.

### Вернуть mode none

`dev-release.py` запрещает повторно промотировать тот же SHA (`rust_candidate_already_current`). Поэтому нельзя безопасно включить mode none, а затем тем же SHA снова включить auto-OAuth через вторую promotion и нельзя вручную вырезать аргумент из drop-in.

Если safe-mode выкладка из RUNBOOK-1 уже выполнена, штатный путь обратно в mode none требует отдельного нового release SHA и полного proof. Команды первой safe-mode выкладки уже находятся в RUNBOOK-1 и здесь не дублируются:

```sh
cd /home/roomhacker/agents-projects/agent-herder && \
python3 deploy/fleet/dev-release.py \
  --catalog /home/roomhacker/agents-projects/.fleet-candidate \
  --release-proof /ABSOLUTE/PATH/TO/RELEASE_PROOF \
  --public-origin https://agent.bezrabotnyi.com \
  --auth-config /home/roomhacker/.config/agent-herder/auth-none.json \
  promote --sha NEW_MAIN_RELEASE_SHA --apply
```

Успех: новый PID/ExecStart содержит `--auth-config /home/roomhacker/.config/agent-herder/auth-none.json`, а локальный no-token `tools/list` возвращает `200`. Если отдельного SHA/proof нет, это открытый release blocker; не обходить его ручным редактированием systemd.

### Вернуть nginx-заглушку

В текущем файле до снятия ACL сохранена копия `/etc/nginx/sites-available/agent.bezrabotnyi.com.bak-mcp-allowlist-20261205`. Восстанавливать её целиком можно только после проверки, что текущие изменения vhost ограничены этим lock-окном:

```sh
sudo diff -u /etc/nginx/sites-available/agent.bezrabotnyi.com.bak-mcp-allowlist-20261205 \
  /etc/nginx/sites-available/agent.bezrabotnyi.com
sudo cp --preserve=mode,ownership,timestamps \
  /etc/nginx/sites-available/agent.bezrabotnyi.com.bak-mcp-allowlist-20261205 \
  /etc/nginx/sites-available/agent.bezrabotnyi.com
sudo nginx -t && sudo systemctl reload nginx
```

Успех: `nginx: configuration file ... test is successful`; внешний `/mcp` снова `403`, локальный путь соответствует текущему runtime mode. Если `diff` показывает чужие изменения, не копировать backup целиком: восстановить только ACL-блок в `location = /mcp`, затем `nginx -t` и reload.

## Открытые вопросы перед окном

- Где лежит release proof для effective SHA после merge и какой конкретный новый release SHA будет промотирован; RUNBOOK-1 прямо требует пересчитать SHA после заморозки main.
- Будет ли выбран рекомендуемый путь: выдать bearer до первого lock-рестарта и промотировать сразу без `--auth-config`, либо сначала выполнить safe-mode путь из RUNBOOK-1. Второй вариант требует отдельного SHA для последующего lock или нового owner-approved pipeline шага.
- Кто завершит OAuth consent для ChatGPT connector и кто проверит одну реальную внешнюю OAuth-сессию после снятия ACL.
- Какой именно локальный OpenCode/Codex client будет использовать OAuth, а какой — file-backed bearer; активная конфигурация сейчас OAuth-capable, но bearer headers отсутствуют.
