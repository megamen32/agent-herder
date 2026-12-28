# Каналы обновления

| Канал | Для кого | Что в нём | Откуда берётся |
|---|---|---|---|
| `dev` | владелец, server-100 | последний `main`, прошедший полный CI | push в `main`, сам |
| `stable` | все остальные | последняя выпущенная версия `vX.Y.Z` | тег, ставится вручную |

Интеграционная ветка одна: `main`. Отдельной релизной ветки нет.

## Когда какой CI

- **Pull request:** короткий. Только затронутые крейты, архитектурные ограничения, а браузерный стенд, если правка его касается. Метка `full-ci` включает полный.
- **Push в `main`:** полный. Релизная сборка, проверки TypeScript и Python, все тесты Rust, восстановление Codex и OpenCode, браузерный стенд. Если мержи идут подряд, из ожидающих прогонов остаётся самый свежий, идущий не прерывается.
- **macOS:** отдельный прогон `macOS checks` на `main` и ночью. Выпуск и `dev` его не ждут: у GitHub часто нет свободных машин macOS, а готовые сборки только для Linux. Красный прогон с упавшими шагами означает настоящую поломку.
- **Выпуск версии:** тот же полный CI заново, на выпускаемом коммите. Красный CI — версии нет.

## Выпустить версию

```sh
git fetch origin && git tag v0.3.0 origin/main && git push origin v0.3.0
```

Или в GitHub: Actions → Release → Run workflow, ввести `v0.3.0`; тег тогда появится сам, после зелёного CI.

- Номер `vX.Y.Z`: исправления увеличивают Z, новое Y, несовместимые изменения X. Номер задаёт только тег, править файлы не нужно.
- `vX.Y.Z-rc.N` — проба выпуска. Публикуется как prerelease, в `stable` не попадает.
- Выпускать можно только коммит из `main` и только номер новее уже выпущенных.
- Выпущенную версию не меняют и тег не переносят. Плохая версия лечится следующим Z.
- Срочное исправление: обычный PR в `main`, затем тег. Отдельных веток под старые версии нет.

## Установить и обновиться

Готовые сборки есть для Linux x86_64 (glibc 2.35 и новее).

```sh
curl -fsSL https://github.com/megamen32/agent-herder/releases/latest/download/install.sh | sh
```

Дальше тем же скриптом из установленной версии:

```sh
~/.local/share/agent-herder/current/install.sh                  # обновиться на своём канале
~/.local/share/agent-herder/current/install.sh --channel dev    # перейти на dev (или обратно: stable)
~/.local/share/agent-herder/current/install.sh --rollback       # вернуть предыдущую версию
```

Скрипт сверяет SHA-256, кладёт версию в `releases/<версия>` и переключает ссылку `current`. Службы он не трогает: `herder-http` перезапускаете вы. Происхождение файла можно проверить: `gh attestation verify <файл> -R megamen32/agent-herder`.

## server-100

Порядок выката не изменился: влитый зелёный PR выкатывается через `rollout-rust-http.py` из артефактов прогона `main` ([dev-release.md](dev-release.md)). `install.sh` там не запускать: у server-100 свой каталог релизов, снимки для отката и отдельный выкат раннера.

## Насколько надёжен выпуск

В тексте каждого релиза есть раздел Reliability: дошли ли колбэки, за сколько и с какой попытки.

- **До выкатки** там ссылка на зелёный полный CI и слова `not measured yet`. Это пишет CI при публикации.
- **После выкатки** раз в час `release-reliability.timer` на server-100 дописывает числа из настоящей работы: сколько было попыток, с какого времени и сколько за 7 дней до выпуска. Обновляются `dev`, последняя пробная и последняя обычная версия. Если новых чисел нет, релиз не меняется.
- Числа берутся из записей самого herder, агенты отчётов не пишут: очередь колбэков в `state.db`, строки `wake` в темах почты, предложения очереди за ресурсом в теме `resources`, время выкатки в `ci-receipts`.
- Очередь за общим ресурсом: освободившийся ресурс держат для следующего 15 минут. Срок написан в самом письме. Разбудили позже или не разбудили — это потеря. Живые проверки очереди (`lease-probe-*`) стоят отдельной строкой.
- «Не подтверждено» — herder не получил квитанцию за 5 минут. Сообщение могло дойти. Предупреждения о недоставленном колбэке в счёт не идут.
- Наружу уходят только количества, задержки и коды ошибок. Имён и id сессий там нет.

Посмотреть без записи: `python3 scripts/release_reliability.py show`. Поставить на сервер: скопировать `scripts/release_reliability.py` и `scripts/release_channel.py` в `~/.local/lib/release-reliability/`, оба файла `deploy/systemd/release-reliability.*` в `~/.config/systemd/user/`, затем `systemctl --user enable --now release-reliability.timer`. Выключить: `systemctl --user disable --now release-reliability.timer`.

## Где это в коде

- `.github/workflows/fleet-session.yml` — короткий и полный CI.
- `.github/workflows/routing.yml`, `macos.yml` — проверки TypeScript и Python; одни и те же шаги на Linux и на macOS.
- `.github/workflows/dev-channel.yml` — публикация `dev` после зелёного `main`. Тег `dev` стоит на месте, меняются только файлы релиза; коммит сборки указан в тексте релиза и в `SOURCE_SHA`.
- `.github/workflows/release.yml` — выпуск версии.
- `scripts/release_channel.py` — правила (чистые функции) и упаковка; `scripts/install.sh` — установка. Тест обоих: `tests/native/test_release_channel.py`.
- `.github/workflows/main-compiles.yml` — сразу после мержа, вне общей очереди: собирается ли `main`. Если нет, `scripts/main_compiles_mail.py` (на server-100 по таймеру `deploy/systemd/main-compiles-mail.timer` раз в 3 минуты) пишет в тему почты `agents` и будит сессию автора последнего мержа. Поставить: скрипт в `~/.local/lib/main-compiles-mail/`, оба юнита в `~/.config/systemd/user/`, `systemctl --user enable --now main-compiles-mail.timer`. Тест: `tests/native/test_main_compiles_mail.py`.
- `scripts/release_reliability.py` — раздел о надёжности; тест `tests/native/test_release_reliability.py`.
