# BezHarness

[English](README.md) · [简体中文](README.zh.md)

Прежнее название — **Agent Herder**. Репозиторий и команда по-прежнему называются `agent-herder`.

В веб-консоли или MCP-клиенте видно, какие сессии агентов ждут ответа и как идёт работа. Для сборки нужны Git, Rust через rustup, Node.js 22.12+ и npm.

```mermaid
flowchart LR
  A["Сессии агентов"] --> B["BezHarness"] --> C["Веб-консоль или MCP"]
```

**С чего начать:** [пастух на трёх страницах](docs/guide.ru.md). Все инструменты по группам: [обзор](docs/overview.md).

## Установка

Linux x86_64 (glibc 2.35+), Docker и сборка на машине не нужны. Скачать готовый архив последнего проверенного dev-релиза:

```sh
curl -fsSL https://github.com/megamen32/agent-herder/releases/download/dev/install.sh | sh -s -- --channel dev
```

С Python 3 одной командой можно установить и запустить личный локальный кабинет.
Харнесс не обязателен: поставьте только тот CLI или AHAP-адаптер, которым будете
пользоваться, а остальные можно добавить позже:

```sh
curl -fsSL https://github.com/megamen32/agent-herder/releases/download/dev/install.sh | sh -s -- --channel dev --start-local
```

Скрипт создаёт отдельный защищённый профиль владельца и состояние провайдера, ждёт
ответа /health и показывает локальный адрес. Даже без установленного харнесса запускается
ядро Herder: общий список, почта, workflow и страницы работают, а харнесс показан как
`not_installed`. Поставьте один нужный харнесс (Codex, OpenCode, Claude или AHAP), а
не все сразу. При первом запуске задайте `AGENT_HERDER_HARNESS`, чтобы выбрать среду;
если её программы нет в `PATH`, задайте `AGENT_HERDER_HARNESS_EXECUTABLE`.
Если для среды нужен адрес сервера, аккаунт браузера или настройки AHAP,
[настройте её защищённый профиль](docs/dev-instance.md). Для компиляции
workflow нужны Node.js и TypeScript, а не среда: укажите абсолютный путь
к `typescript/lib/typescript.js` в `AGENT_HERDER_TYPESCRIPT_MODULE`.
Не закрывайте терминал; Ctrl-C останавливает только этот кабинет.
Локальные процессы могут действовать от имени владельца: не открывайте этот порт наружу
и не используйте режим на общем сервере. Повторный запуск обновляет файлы, не меняет
профиль и данные и не перезапускает работающий кабинет. [Каналы релизов](docs/release-channels.md).

### Сборка из исходников

```sh
git clone https://github.com/megamen32/agent-herder.git
cd agent-herder
npm ci
npm run build
```

## Первый запуск из исходников или со своим профилем

По [инструкции](docs/dev-instance.md) создайте отдельный профиль владельца и каталоги состояния и аренды. Подставьте путь к защищённому профилю вместо примера.

```sh
npm start -- --trusted-owner-profile /protected/owner.json --listen 127.0.0.1:18787 --web-root dist/web-static
```

Откройте `http://127.0.0.1:18787/`. У нового профиля список сессий может быть пустым. Подключите MCP-клиент к `/mcp` на том же адресе и запросите `tools/list`. [Доступ по HTTP](docs/rust-http-auth.md) · [Автопилот](docs/autopilot.md)
