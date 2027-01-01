# BezHarness

[English](README.md) · [简体中文](README.zh.md)

BezHarness (ранее **Agent Herder**) помогает разработчикам с ИИ-агентами разбивать цель на задачи, поручать каждую задачу подходящей модели без переплаты и видеть в одной веб-консоли, где нужен человек.

<img src="docs/assets/readme-hero.png" width="800" alt="Веб-консоль BezHarness с вымышленными проектами и сессиями агентов">

## Установка

На своём компьютере с Ubuntu x86_64, `curl` и Python 3:

```sh
curl -fsSL https://github.com/megamen32/agent-herder/releases/download/dev/install.sh | sh -s -- --channel dev --start-local
```

Откройте локальный адрес, который покажет команда. Консоль открывается без подключённых агентов. Для работы достаточно любой одной поддерживаемой среды запуска агентов (harness).

Запускайте локальный режим только на личном компьютере и не открывайте его порт наружу.

Если настроить уведомления, вопросы и сообщения о завершении работы будут приходить на телефон или компьютер.

## Дополнительно

**Начать работу**
- [Подключить первую среду запуска агентов](docs/local-install.md#connect-a-harness)
- [Краткое руководство по BezHarness](docs/guide.ru.md) · [Обзор инструментов](docs/overview.md)
- [Общие цели и списки дел](docs/goal-tree.md) · [Выбор модели](docs/system/models-and-routing.md)
- [Автопилот](docs/autopilot.md) · [Вопросы](docs/system/human-requests.md) · [Уведомления о завершении](docs/owner-notices.md)

**Настройка и обслуживание**
- [Установка без запуска, обновление и диагностика](docs/local-install.md)
- [Сборка из исходников и запуск со своим профилем](docs/local-install.md#build-from-source)
- [Подключение MCP и настройка доступа по HTTP](docs/local-install.md#mcp-and-http-access)
- [Каналы релизов](docs/release-channels.md) · [Работа на нескольких машинах](docs/harness-mesh.md)
