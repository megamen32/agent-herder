# Intel Mac для CI

Раннер Mac регистрируется **только в приватном** `megamen32/agent-herder-intel-ci`.
В публичном репозитории автор форка может изменить YAML, удалить `if` и
указать метку раннера напрямую. Одобрение запуска внешних PR
(`all_external_contributors`) не меняем. В приватном репозитории нет PR
воркфлоу, внешних участников, секретов Actions или копии рабочего дерева.

Выбранные нативные Intel-проверки без архива идут на свою машину, когда
она предложена и PR из своего репозитория. Брокер самостоятельно сверяет
head и base по ID репозитория, открытый PR, текущий head SHA и точный
тестовый merge SHA через API GitHub. Доверенный диспетчер использует
переиспользуемый workflow с публичного `main`, а код для проверки скачивает
по этому SHA без токена. Статусы `mac-intel/<run>/<attempt>` служат только
квитанциями транспорта; за результат отвечает публичный job.

При занятом или отключённом раннере брокер убирает `MAC_INTEL_RUNNER`. Если
предложение успело попасть в запуск, но раннер не взял работу, запрос ждёт до
трёх минут, затем стартует `macos-15-intel` у GitHub. Ошибка теста на Intel
не маскируется повтором у GitHub. Нативные arm64, архивы (в том числе
`full-ci`), проверки форков и запуски не от PR остаются у GitHub. Linux-выкатка
не зависит от этого маршрута. Обычная выборка платформ не меняется.

## Установка

1. Создать приватный `megamen32/agent-herder-intel-ci` с защищённой веткой
   `main`. После слияния изменений в публичный `main` положить в приватный
   `.github/workflows/intel.yml` файл `intel.yml` отсюда. Не включать брокер заранее.
2. Администратор Mac создаёт отдельную **стандартную** учётку `herderci` без
   графического сеанса, связки ключей владельца, токенов, SSH-ключей или
   доступа к Chrome/BezBrowser. Не использовать `nikitarozanov` или другой
   рабочий аккаунт. На `mac-intel-node` найден Xcode с SDK 14.5 через
   `DEVELOPER_DIR`; системный выбор Xcode (CLT SDK 14.4) не меняем.
3. Под `herderci` создать каталог `/Users/herderci/intel-ci` с правами 0700,
   скачать и проверить GitHub Actions runner **macOS x64** по контрольной
   сумме из настроек **приватного** репозитория. Установить Rust официальным
   rustup с `CARGO_HOME=$HOME/intel-ci/cargo` и `RUSTUP_HOME=$HOME/intel-ci/rustup`,
   не меняя профиль; Node 22 устанавливает Actions в `tool-cache`.
   Скопировать `clean-work.sh` в каталог раннера с правами 0755.
   Одноразовый токен регистрации передать непосредственно `config.sh`,
   не сохраняя в файлах или истории: `./config.sh --unattended --url https://github.com/megamen32/agent-herder-intel-ci --name mac-intel-node --labels herder-private-intel --work _work --token "$REGISTRATION_TOKEN"`.
   Служебные учётные данные регистрации необходимы; пользовательских и
   репозиторных секретов у раннера нет.
4. Администратор устанавливает plist как root:wheel 0644 в
   `/Library/LaunchDaemons/com.agent-herder.intel-ci.plist` и запускает
   `sudo launchctl bootstrap system /Library/LaunchDaemons/com.agent-herder.intel-ci.plist`.
   **Демон выполняется от herderci**, работает без GUI, с nice 15,
   типом Background и четырьмя задачами Cargo. После job удаляется только
   временная директория checkout. Данные раннера находятся в одном каталоге.
   Второй Mac (`mac-mini-node`) ставится так же с другим именем регистрации;
   брокер использует его как резерв без второго одновременного запуска.
5. На server-100 установить `watch.py` в `~/.local/lib/mac-intel-ci/`, а
   `mac-intel-ci.service` и `mac-intel-ci.timer` — в `~/.config/systemd/user/`.
   В `~/.config/mac-intel-ci/broker.env` (0600) положить `GH_TOKEN_PUBLIC`
   (Actions/Pull requests read, Variables/Commit statuses write в публичном
   репозитории) и `GH_TOKEN_PRIVATE` (Administration read для списка раннеров
   и Actions write в приватном). Этот файл не копируется на Mac. После
   появления раннера online выполнить `systemctl --user daemon-reload` и
   `systemctl --user enable --now mac-intel-ci.timer`. Для паузы выключить
   таймер и снять предложение: `gh variable delete MAC_INTEL_RUNNER -R megamen32/agent-herder`
   (если есть).

## Живая приёмка

- Открыть обычный свой PR с изменением Intel/macOS, не `full-ci`. Записать
  ссылки, `runner_name`, время ожидания и время выполнения из Actions API
  приватного прогона и сравнимого Intel job GitHub. Сверить проверенный merge SHA.
- После завершения job остановить демон (`sudo launchctl bootout
  system/com.agent-herder.intel-ci`), дождаться исчезновения предложения и
  запустить следующий подходящий PR: его Intel job должен пройти у GitHub.
- После обязательного одобрения GitHub проверить внешний PR: приватной
  диспетчеризации нет даже при попытке изменить YAML/вставить метку.
  Затем вернуть демон в работу с `bootstrap`. Не трогать Chrome/BezBrowser.
