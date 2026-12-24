# BezHarness

[English](README.md) · [简体中文](README.zh.md)

Прежнее название — **Agent Herder**. Репозиторий и команда по-прежнему называются `agent-herder`.

В веб-консоли или MCP-клиенте видно, какие сессии агентов ждут ответа и как идёт работа. Для сборки нужны Git, Rust через rustup, Node.js 22.12+ и npm.

```mermaid
flowchart LR
  A["Сессии агентов"] --> B["BezHarness"] --> C["Веб-консоль или MCP"]
```

[Что умеет herder: функции и инструменты на одной странице](docs/overview.md)

## Установка

```sh
git clone https://github.com/megamen32/agent-herder.git
cd agent-herder
npm ci
npm run build
```

## Первый запуск

По [инструкции](docs/dev-instance.md) создайте отдельный профиль владельца и каталоги состояния и аренды. Подставьте путь к защищённому профилю вместо примера.

```sh
npm start -- --trusted-owner-profile /protected/owner.json --listen 127.0.0.1:18787 --web-root dist/web-static
```

Откройте `http://127.0.0.1:18787/`. У нового профиля список сессий может быть пустым. Подключите MCP-клиент к `/mcp` на том же адресе и запросите `tools/list`. [Доступ по HTTP](docs/rust-http-auth.md) · [Автопилот](docs/autopilot.md)
