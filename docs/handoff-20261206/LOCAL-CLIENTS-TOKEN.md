# Agent Herder: локальные клиенты и токен хозяина (06.12.2026, ~10:15 MSK)

Шаги 1–2 выполнены только чтением и одной правкой; мост и nginx не тронуты, боевой хердер не рестартовался.
Значение токена нигде не печаталось и не записывалось: правка OpenCode содержит только ссылку на файл.

## Состояние

- Мост: `/etc/nginx/conf.d/herder-mcp-bridge.conf` (geo+map, root 0600) и строка 104 vhost
  `/etc/nginx/sites-available/agent.bezrabotnyi.com` в `location = /mcp`:
  `proxy_set_header Authorization $herder_mcp_authorization;`. Не менялись (mtime 02:54 и 04:08), reload не было.
- Прямая проба `POST 127.0.0.1:18787/mcp` с `Host: agent.bezrabotnyi.com`: токен из файла → 200; без заголовка → 401 с challenge.
  Без нужного Host хердер отдаёт 403 ещё до замка — поэтому прямые клиенты `http://127.0.0.1:18787/mcp` не работают уже сейчас.
- OpenCode: `~/.config/opencode/opencode.json` → `mcp.servers.agent-herder.headers.Authorization =
  "Bearer {file:/home/roomhacker/.config/agent-herder/mcp-token}"` (3 строки, режим 600; копия `opencode.json.bak-token-20261206`).
  Работающий сервер (PID 3590, порт 4095) перечитал конфиг и переподключил MCP: `opencode mcp list` → connected, вызов инструмента работает.

## Кто как ходит и кто передаёт токен

| Клиент | Конфиг | Путь | Токен сейчас | Как передать |
|---|---|---|---|---|
| OpenCode (сервер 4095, все сессии incl. OpenChamber) | `~/.config/opencode/opencode.json` | nginx | **сделано**: `{file:…}` | подстановка по всему тексту конфига при загрузке (v2.4.3, `ConfigVariable.substitute`), содержимое trim; `config.headers` → transport при connect |
| Codex (демон PID 942183, `codex-managed-runtime.service`) | `~/.codex/config.toml` `[mcp_servers.agent-herder]` | nginx | нет | `bearer_token_env_var = "AGENT_HERDER_MCP_TOKEN"`; переменная читается из окружения демона |
| ZCode | `~/.zcode/cli/config.json` `mcp.servers.agent-herder` | nginx | свой литерал, **неверен** (401) | заменять литерал (подстановки `{file:`/`{env:` в ZCode не найдены) |
| Claude Code | `~/.claude.json` `mcpServers.agent-herder` | nginx | устаревший OAuth-литерал (**401**), refresh-токена нет | повторный OAuth sign-in хозяином или статический заголовок |
| GPTAdmin ShellMCP child `agent-herder` | `/etc/gptadmin/mcp-supervisor.json` [16] | nginx | `Bearer ${AGENT_HERDER_HTTP_TOKEN}` — **переменной нет в окружении** `gptadmin-node@server-100` | добавить переменную в `/etc/gptadmin-node/server-100/gptadmin.env` + рестарт `gptadmin-node@server-100`; в GPTADMIN-HEADER.md названо иное имя (`HERDER_MCP_TOKEN`) |
| Hermes | `~/.hermes/config.yaml` | hub `mcp.bezrabotnyi.com` → stdio `AgentHerder` (`agent-herder-v1`) | не клиент `/mcp` через nginx | не затронут |
| Qoder | `~/.qoder/mcp.json` `http://127.0.0.1:18787/mcp` | напрямую, без токена | 403 по Host уже сейчас, процесс не запущен | url → `https://agent.bezrabotnyi.com/mcp` + заголовок |

Окружение демона Codex: `watchdog.py --supervise` запускает `codex app-server --listen unix://` через `Popen` без `env=`,
юнит не имеет `EnvironmentFile`; переменные приходят из окружения systemd user manager (`~/.config/environment.d/*.conf`).
Поэтому новая переменная требует drop-in с `EnvironmentFile=` и **рестарта демона**.

## Почему Codex не поправлен сейчас

Без переменной в окружении демон падает на старте MCP с `Missing environment variable` — новые потоки Codex
теряют `agent-herder` сразу, ещё до снятия моста. Правка допустима только вместе с рестартом демона.

## Снятие моста (после решения по Codex; мост не удалять, а переименовать — в нём токен)

```sh
sudo -n cp --preserve=mode,ownership,timestamps /etc/nginx/sites-available/agent.bezrabotnyi.com /etc/nginx/sites-available/agent.bezrabotnyi.com.bak-bridge-removal-20261206 \
&& sudo -n sed -i 's/proxy_set_header Authorization \$herder_mcp_authorization;/proxy_set_header Authorization \$http_authorization;/' /etc/nginx/sites-available/agent.bezrabotnyi.com \
&& sudo -n mv /etc/nginx/conf.d/herder-mcp-bridge.conf /etc/nginx/conf.d/herder-mcp-bridge.conf.removed-20261206 \
&& sudo -n nginx -t && sudo -n systemctl reload nginx
```

Выражение sed меняет ровно строку 104 (проверено сухим прогоном). Если `nginx -t` не пройдёт, цепочка остановится до reload;
рабочий nginx останется на старой памяти, файлы вернуть командой отката.

Проверка после снятия:

```sh
opencode mcp list | grep agent-herder                                   # должно быть connected
sudo -n tail -n 300 /var/log/nginx/agent-herder.access.log | grep -c -E '^192\.168\.2\.250 .*"POST /mcp[^"]*" 401'   # должно быть 0
```

## Откат (вернуть мост)

```sh
sudo -n mv /etc/nginx/conf.d/herder-mcp-bridge.conf.removed-20261206 /etc/nginx/conf.d/herder-mcp-bridge.conf \
&& sudo -n cp --preserve=mode,ownership,timestamps /etc/nginx/sites-available/agent.bezrabotnyi.com.bak-bridge-removal-20261206 /etc/nginx/sites-available/agent.bezrabotnyi.com \
&& sudo -n nginx -t && sudo -n systemctl reload nginx
```

Если vhost меняли после копии — не восстанавливать файл целиком, а вернуть только строку 104.

## Codex: подготовка (не выполнена)

Вариант A — окружение, как в рунбуке (нужен рестарт демона, в окне, до снятия моста):

```sh
( umask 077; printf 'AGENT_HERDER_MCP_TOKEN=%s\n' "$(tr -d '\r\n' < /home/roomhacker/.config/agent-herder/mcp-token)" > /home/roomhacker/.config/agent-herder/codex-mcp-token.env )
mkdir -p ~/.config/systemd/user/codex-managed-runtime.service.d
printf '[Service]\nEnvironmentFile=%%h/.config/agent-herder/codex-mcp-token.env\n' > ~/.config/systemd/user/codex-managed-runtime.service.d/50-herder-mcp-token.conf
systemctl --user daemon-reload
systemctl --user restart codex-managed-runtime.service      # обрывает Codex-потоки до переподключения
cp --preserve=mode,ownership,timestamps ~/.codex/config.toml ~/.codex/config.toml.bak-token-20261206
# затем в секцию [mcp_servers.agent-herder] добавить: bearer_token_env_var = "AGENT_HERDER_MCP_TOKEN"
```

Порядок строгий: сначала рестарт с переменной, потом строка конфига.

Вариант B — без рестарта: литерал `[mcp_servers.agent-herder.http_headers] Authorization = "Bearer <содержимое файла>"`,
как уже сделано для `noticeplace` в том же файле. Действует для новых потоков сразу, но это вторая открытая копия токена.

## Что ломается при снятии моста у уже запущенных сессий

Streamable HTTP шлёт заголовки, захваченные при подключении, поэтому 401 наступает на следующем же запросе, а не при переподключении.

- OpenCode: переподключился уже с заголовком — должен работать; заголовок «на проводе» под мостом не виден, проверить сразу после снятия.
- Codex: все потоки демона теряют `agent-herder` до рестарта демона с переменной и строкой конфига.
- ZCode, ShellMCP child `agent-herder`, Claude Code: 401 до собственных правок.
