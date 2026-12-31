# Каналы обновления

| Канал | Для кого | Что в нём | Откуда берётся |
|---|---|---|---|
| `dev` | владелец, server-100 | последний `main`, прошедший полный CI | push в `main`, сам |
| `stable` | все остальные | последняя выпущенная версия `vX.Y.Z` | тег, ставится вручную |

Интеграционная ветка одна: `main`. Отдельной релизной ветки нет.

## Когда какой CI

- **Pull request:** короткий. Только затронутые крейты, архитектурные ограничения, а браузерный стенд, если правка его касается. Метка `full-ci` включает полный. Черновик занимает одну машину: сборка и юнит-тесты затронутых крейтов. Остальное начинается, когда его переводят в готовые. Нужны проверки, но вливать рано: готовый PR с меткой `hold`.
- **Пачка (`merge-batch/…`):** полный и короткий вместе, один раз на все её PR: `merge-green` сам ставит ей метку `full-ci`. PR, собранному руками (строка `Joins:`), метку ставит автор. macOS только по изменённым файлам.
- **Push в `main`:** полный. Релизная сборка, проверки TypeScript и Python, все тесты Rust, восстановление Codex и OpenCode, браузерный стенд. Тесты, которые на тех же самых файлах уже прошли в пачке, не повторяются (`scripts/tested-tree.py`); сборки идут всегда. Если мержи идут подряд, из ожидающих прогонов остаётся самый свежий, идущий не прерывается.
- **macOS:** обычные изменения проверяются на Linux. Лёгкий Linux-селектор запускает отдельный Mac runner только при изменениях платформенного кода, сборочных входов или при явном `full-ci`. На PR и пачке он проверяет, что всё собирается, и гоняет родные тесты; архив для выпуска (37 минут) строится на `main`, ночью и при выпуске. По умолчанию arm64; Intel добавляется для x86-специфичных изменений или `full-ci`. Каждый день проверяется arm64, раз в неделю Intel; релизный тег проверяет обе поддерживаемые архитектуры, ручной запуск позволяет выбрать одну или обе. Linux-выпуск и `dev` не блокируются очередью Mac runner. Фактический красный шаг виден как ошибка, не переводится в зелёный. Успешный Mac runner сохраняет проверенный архив с точным SHA исходников; PR-архив остаётся внутренним CI-артефактом, публикация возможна только через проверенный release-канал без повторной сборки.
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

Готовые сборки есть для Linux x86_64 (glibc 2.35 и новее) и macOS Apple
Silicon (`aarch64-apple-darwin`). Каждый успешный push в `main` получает
нативный arm64-архив с тем же `SOURCE_SHA`; после проверки он прикрепляется к
опубликованному `dev`.

Пока нет первого стабильного тега, используйте опубликованный канал dev (тот же проверенный архив из CI, без сборки на вашей машине):

```sh
curl -fsSL https://github.com/megamen32/agent-herder/releases/download/dev/install.sh | sh -s -- --channel dev
```

На macOS установите и включите LaunchAgent одной командой:

```sh
curl -fsSL https://github.com/megamen32/agent-herder/releases/download/dev/install.sh | sh -s -- --channel dev --autostart
```

Повтор этой команды скачивает новую версию, переключает `current` и
перезапускает LaunchAgent. Проверка после перезапуска: `curl -fsS
http://127.0.0.1:18787/health`.

В WSL эта же команда ставит systemd user unit и скрытую задачу Windows на
вход в систему:

```sh
curl -fsSL https://github.com/megamen32/agent-herder/releases/download/dev/install.sh | sh -s -- --channel dev --autostart
```

Задача запускается без окна действием `wscript.exe //B //Nologo
hidden.vbs hold-wsl.cmd`; `-WindowStyle Hidden` для PowerShell не
используется, потому что он может на мгновение показать окно.

В версиях с поддержкой `--start-local` добавьте этот флаг к той же команде, если на личной машине установлен Python 3. Она запускает новый локальный кабинет только на 127.0.0.1:18787 (можно задать `AGENT_HERDER_LOCAL_PORT`), проверяет /health и оставляет процесс на переднем плане. Состояние хранится в `AGENT_HERDER_HOME/local`, вне каталогов releases. Если Codex отсутствует, Herder запускается без адаптера. Когда Codex появится в `PATH` или будет задан через `AGENT_HERDER_CODEX_EXECUTABLE`, следующий запуск создаст профиль Codex на той же базе и сохранит исходный профиль кабинета. Первый вход в Codex выполняется самим владельцем по напечатанной команде. Не включайте такой локальный режим на многопользовательских машинах: локальные процессы имеют доступ владельца.

После публикации стабильного тега:

```sh
curl -fsSL https://github.com/megamen32/agent-herder/releases/latest/download/install.sh | sh
```

Дальше тем же скриптом из установленной версии:

```sh
~/.local/share/agent-herder/current/install.sh                  # обновиться на своём канале
~/.local/share/agent-herder/current/install.sh --channel dev    # перейти на dev (или обратно: stable)
~/.local/share/agent-herder/current/install.sh --rollback       # вернуть предыдущую версию
```

Скрипт сверяет SHA-256, кладёт версию в `releases/<версия>` и переключает ссылку `current`. Без `--autostart` службы он не трогает. Происхождение файла можно проверить: `gh attestation verify <файл> -R megamen32/agent-herder`.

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
- `.github/workflows/routing.yml`, `macos.yml`, `scripts/platform-ci-needed.py` — общие TypeScript/Python проверки, выбор затронутой платформы, нативные Mac-тесты и архив с точным SHA. Каждый `main` получает arm64-архив для `dev`; стабильные теги проверяют обе архитектуры.
- `.github/workflows/dev-channel.yml` — публикация `dev` после зелёного `main`. Тег `dev` стоит на месте, меняются только файлы релиза; коммит сборки указан в тексте релиза и в `SOURCE_SHA`.
- `.github/workflows/release.yml` — выпуск версии.
- `scripts/release_channel.py` — правила (чистые функции) и упаковка; `scripts/install.sh` — установка. Тест обоих: `tests/native/test_release_channel.py`.
- `scripts/start-local.py` preserves local authority and passes meshd/mail variables even without an adapter. For a Codex profile it uses real `~/.codex` and enables `codex_metadata_inventory`. `scripts/platform_service.py` installs LaunchAgent on macOS, systemd user unit and hidden Windows login task in WSL; dry-run is tested in `tests/native/test_platform_service.py`.
- `.github/workflows/main-compiles.yml` checks whether `main` builds immediately after merge, outside the shared queue. The `ci-repair` recipe handles red checks; the old `main-compiles-mail.timer` on server-100 remains disabled because it woke the merge author with a duplicate request. The GitHub check stays enabled.
- `scripts/release_reliability.py` — раздел о надёжности; тест `tests/native/test_release_reliability.py`.


## Нативные архивы macOS

Поддерживаются Apple Silicon (`aarch64-apple-darwin`) и Intel (`x86_64-apple-darwin`).
Архив macOS содержит `SOURCE_SHA`, `VERSION` и `TARGET`; его имя включает полный
SHA исходного коммита, а рядом лежит SHA256. Проверка и упаковка идут одним
нативным прогоном. Публикация только уже готовых архивов возможна после
успешного прогона из того же репозитория (не PR) и появления Linux-релиза
с совпадающими `SOURCE_SHA` и `VERSION`. Порядок завершения не важен.
Новая ревизия dev не может случайно получить архив предыдущей.

Установщик на Mac выбирает соответствующую архитектуру, проверяет SHA256 и
внутренние маркеры. Если Mac-архив ещё не готов или dev успел обновиться,
установленная версия не меняется. Повторите команду после появления архива.

Тег, созданный автоматически из Release workflow с GITHUB_TOKEN, может
не запустить новое событие push. Для ранее не проверенного стабильного тега
можно явно запустить существующий workflow macOS checks на этом теге:
```sh
gh workflow run macos.yml --ref v0.3.0 -f architecture=both
```
Для уже проверенного Mac-прогона предусмотрена ручная публикация по его
run_id через Publish checked macOS release assets; сборка не повторяется.


## Как перестать править заменённый код

В `docs/replaced-code.json` каждого проекта — точные пути `old` и `replacement`
и версия `remove_in`. PR с добавлением строк в старый файл краснеет; удаление
строк проходит, пока не наступила версия полного удаления. Даты `REMOVE_AFTER`
для отдельных участков кода остаются в действующей проверке и в список не дублируются.
Herder сравнивает с тегами версий и с версией готовящегося выпуска, BezHands —
с номером сборки в `VERSION`. Начальные сроки в списках — рабочие ориентиры.

Для срочного ремонта старого файла добавьте в описание PR строку
`Replaced-code emergency: <что сломалось и почему нельзя исправить в замене>`.
Она разрешает только добавления в старые файлы, не просрочку и не новый
выключенный флаг. Итог шага GitHub Actions считает заблокированные пути,
пути с исключением, новые выключенные настройки и просроченные пути.
Проверка настроек ищет типовые объявления (`enable_*`, `*_enabled`, `feature_*`
и `*_feature` со значением `false`, `off`, `disabled`, `0` или `no`); это не
анализ поведения программы и он не распознаёт произвольные вычисляемые значения.
