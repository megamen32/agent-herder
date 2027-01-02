# Короткий dev-release контур

На server-100 всё это делает одна команда, [`herder-rollout`](rollout.md); ниже описаны шаги, из которых она состоит.

Для первого изолированного запуска из исходников см. [документ про dev-инстанс](dev-instance.md).

Короткие команды поверх существующего guarded rollout:

    cargo build --locked --release --manifest-path crates/herder-http/Cargo.toml
    python3 deploy/fleet/dev-release.py --rust-binary crates/herder-http/target/release/herder-http build --sha HEAD
    python3 deploy/fleet/dev-release.py green --sha <sha> --apply
    python3 deploy/fleet/dev-release.py promote --sha <sha> --apply
    python3 deploy/fleet/dev-release.py rollback --apply
    python3 deploy/fleet/dev-release.py stop --apply

В status установленный релиз называется blue, staged-кандидат — green.
Green сверяет бинарник с манифестом релиза. Команды promote и rollback вызывают
rollout-rust-http.py, который проверяет право на выкладку и текущую ревизию,
перезапускает службу и сверяет путь запущенного процесса. Обёртка не меняет current и systemd drop-in напрямую.
Без --apply promote, rollback и stop печатают план и ничего не меняют в
live-сервисе.

После зелёного `main` workflow `Install green main on dev targets` вызывает
`deploy/fleet/auto-dev-rollout.py` на self-hosted dev runner. Его приватный
`targets.json` содержит по одной записи на цель:

```json
{"targets":[{"name":"server-100",
  "observe":["/path/to/read-current-running-revision"],
  "promote":["python3","deploy/fleet/dev-release.py","--catalog","/path/to/catalog","promote","--sha","{sha}","--apply"],
  "verify":["/path/to/read-live-revision","{sha}"],
  "rollback":["python3","deploy/fleet/dev-release.py","--catalog","/path/to/catalog","rollback","--expect-current","{sha}","--apply"]}]}
```

Перед первой заменой каждой цели `observe` без аргумента `{sha}` должен
прочитать фактически запущенную ревизию и вернуть последней строкой JSON
`{"revision":"<40-char-sha>"}`. Старый приватный targets.json без
этой команды не допускается к выкладке: ошибка конфигурации возникает до
первого promote, нет безопасного значения по умолчанию. Обновляется только
конфигурация на штатном runner, секреты и реальные команды проверяются
оператором.

`{sha}` обязателен в `promote`, `verify` и `rollback`. Rollback обязан
проверить, что именно этот кандидат всё ещё работает, до выбора receipt;
штатная команда `dev-release.py rollback --expect-current {sha} --apply`
сравнивает текущий SHA и передаёт тот же SHA в существующий CAS выкладки.
Так смена ревизии между observe и rollback не откатывает чужой выпуск.
Прежняя ручная команда rollback без флага сохраняет своё поведение. `verify` проверяет штатный пользовательский путь без побочных
эффектов и печатает последней строкой JSON с точной запущенной ревизией;
проверка выполняется для прежней ревизии до выкладки и для кандидата после.
До promote в приватном receipt сохраняется проверенная прежняя ревизия.

При ошибке promote/verify `observe` повторно читает реальную ревизию:
если работает прежняя, она проверяется без повторного отката; если работает
наш кандидат, выполняется штатный rollback, затем повторные observe и verify
прежней ревизии. Если ревизия неизвестна или уже сменилась на третью, чужую
выкладку не трогают. Успешный код возврата rollback без подтверждения
прежней ревизии и проверки пользовательского пути не означает восстановление.
Ошибка одной цели не отменяет остальные; финальный batch receipt остаётся
`failed` даже при подтверждённом восстановлении, чтобы batch не исчезал из
истории. В квитанции read-only probes остаются только код возврата и ревизия.

Перед promote кандидат должен быть потомком установленной ревизии и входить
в origin/main. Готовность MCP подтверждается ответом native tools/list от нового
процесса с настроенными Host и Origin, а не только статусом systemd. Это
локальная проверка приложения; внешний прокси проверяется отдельно.
Rollback между Rust-релизами восстанавливает сохранённые node-config и
drop-in целиком; текущие параметры origin, порта и профилей их не заменяют.
Без полного снимка откат не выполняется.

### Остановка юнита и срок скрипта

`rollout-rust-http.py` после `systemctl stop` ждёт настоящего конца остановки до 240 с сверх самой команды
(`TimeoutStopSec=30` у unit, затем SIGKILL и ещё ~30 с до `failed`): поток в `fsync` ядро не прерывает даже
SIGKILL, процесс выходит только когда вернётся диск. Состояния systemd разбираются чистой функцией
`stop_verdict` (`check-rust-http.py`): идёт остановка — ждать; `failed` без процесса — `reset-failed`; `auto-restart`
после таймаута — ещё один `stop`; `active` — отказ (запустил кто-то другой); живой процесс до конца срока — прежний
`unit_not_stoppable`. Так же и при откате. Внешний `timeout` вокруг скрипта ставьте не меньше 900 с (выкат и возможный
откат ждут остановку по очереди), само значение `TimeoutStopSec` не менялось.

## Необязательная пара исполнителя и process-config

HTTP-релиз может содержать `herder_process_worker` и `process-config.json`.
Сборщик принимает эту пару целиком, вместе с фактической ревизией обоих
бинарников и явным списком доверенных профилей владельцев:

```bash
python3 deploy/fleet/dev-release.py \
  --rust-binary /absolute/artifacts/herder-http \
  --process-worker /absolute/artifacts/herder_process_worker \
  --process-config /absolute/installation/process-input.json \
  --process-source-sha "$actual_source_sha" \
  --trusted-owner-profile /absolute/owner-one.json \
  --trusted-owner-profile /absolute/owner-two.json \
  build --sha "$actual_source_sha"
```

Готовые файлы собирает GitHub на push в `main` (job «Rust core release
build and external door»), на server-100 Cargo для выката не нужен. Если коммиты
идут подряд, полный прогон получает не каждый: идущий доходит до конца, а из
ожидающих остаётся самый свежий. Выкатывайте последний зелёный `main`:

```bash
run=$(gh run list -R megamen32/agent-herder -w fleet-session.yml -s success -c "$actual_source_sha" --json databaseId -q '.[0].databaseId')
gh run download "$run" -R megamen32/agent-herder -n release-binaries -D "$scratch"
tar --zstd -C "$scratch" -xf "$scratch/release-binaries.tar.zst"
(cd "$scratch" && sha256sum -c SHA256SUMS && test "$(cat SOURCE_SHA)" = "$actual_source_sha")
```

Внутри `herder-http`, `herder_native_stdio`, `herder_process_worker`,
`herder_state_migrate`, `herder_zcode_ahap` и `ahap-owner-bootstrap`. Они хранятся 14 дней. Следующий push в `main`
идущую сборку не отменяет.

Нужны файлы пропущенного коммита (срочный выкат, поиск виновного): запустите тот
же прогон на временной ветке, затем скачайте файлы командами выше. Ручной запуск
на самом `main` ничего не собирает (все задания пропущены): у его коммита уже
есть свой прогон. Упавший прогон повторяйте через `gh run rerun <run> --failed`.

```bash
gh api repos/megamen32/agent-herder/git/refs -f ref="refs/heads/build-$actual_source_sha" -f sha="$actual_source_sha"
gh workflow run fleet-session.yml -R megamen32/agent-herder --ref "build-$actual_source_sha"
# после прогона
gh api -X DELETE "repos/megamen32/agent-herder/git/refs/heads/build-$actual_source_sha"
```

Это упаковка уже собранных файлов, а не запуск Cargo. Оба бинарника должны
происходить из одной зафиксированной ревизии; сохраняйте отдельный результат
сборки с её исходной ревизией и хешами. Значение `--process-source-sha`
объявляет эту проверенную связь, но само по себе её не доказывает. Если новая
сборка необходима, явно направьте **оба** каталога Cargo, target и build-dir,
в принадлежащий задаче SSD scratch с действующей блокировкой производителя.
Не полагайтесь на глобальную настройку build-dir на HDD.

Добавьте все выбранные профили отдельными `--trusted-owner-profile`.
Число профилей здесь не задано: для установки с шестью действующими профилями
передаются все шесть. Произвольный principal из запроса не становится
администратором: `administrators` должен выводиться из доверенных профилей
для указанного `node_ref`. Эти профили и их хеши входят в манифест.

Пути выбранных профилей сохраняются в исходном порядке и написании. Для
существующих ссылок в их родительских каталогах манифест отдельно закрепляет
реальный путь файла, device/inode, UID/mode, размер, времена изменения, хеш
и идентичность/содержимое каждого промежуточного symlink. Наблюдение снимается
до и после чтения. Выкат и откат сравнивают то, что имеет значение: путь, куда ведут ссылки,
права и байты. Владелец должен быть root или тем, кто выкатывает. Новый владелец, inode или время
при тех же байтах (chown, копия, восстановление) ничему не мешают.
Ссылка на месте самого файла профиля не допускается. Это исключение только
для проверенных путей профилей; worker, config и каталоги данных по-прежнему
обязаны быть каноническими. Сравнение с прежним argv не разрешает незаметно
ввести другой профиль или новое написание пути.

Входная конфигурация использует типизированную схему `ProcessRuntimeConfig`.
Этот путь поддерживает существующую локальную `resources.route`, сохраняет
`remote_executors`, если они заданы, и проверяет неизвестные поля. Рабочие
каталоги execution/resources должны уже существовать, принадлежать владельцу
выкладки и быть каноническими. Для первого ExecutionStore допустим специально
подготовленный пустой каталог: native ExecutionStore создаёт собственный
`store.json`. Если файл уже есть, его узел должен совпадать. Resource authority
должна быть заранее законно подготовлена: точный `storage.json` с её schema
и storage_id обязателен даже при первой выкладке, потому что процесс сам
не создаёт этот маркер. Сборка и green не создают маркеры, ресурсы, сессии,
claims или права.

Необязательный `scratch_policy` связывает один ExecutionStore с конкретным
SSD scratch root по path/device/inode, задаёт лимиты приёма и срок хранения,
а также хеш установленной программы маркировки. Значения политики задаёт
оператор; общих бюджетов по умолчанию в сборщике нет. Существующий
`scratch-policy.json` должен точно совпадать. Рабочие данные и результаты
ExecutionStore остаются за пределами expiring scratch.

Сборщик изменяет во входной конфигурации только `worker`, направляя его на
неизменяемый файл внутри того же HTTP-релиза. Дополнительное поле
`process_runtime` в `rust-runtime.json` закрепляет оба пути, хеши, исходную
ревизию, профили и идентичность каталогов данных. Повторная упаковка других
байтов под той же ревизией запрещена. Без входов пары старый формат манифеста
и drop-in сохраняется.

При promote нужны прежние явные настройки профилей, auth-config, web-root,
origin и порта. `--web-root` передаётся обёрткой в существующий rollout.
Для paired-перехода их изменение относительно текущего drop-in запрещено;
отдельная существующая операция same-revision-config сохраняет свои CAS
проверки. Сами профили пары должны точно совпадать с её манифестом.
Параллельные rollouts сериализуются эксклюзивным flock на
`<catalog>/.rollout.lock`. Проверки merged-main, ancestry и отката
также сохраняются. Переход с paired-релиза на plain без `--rollback`
запрещён: он молча терял бы enrollment process-worker'а.

Drop-in выбирает конфигурацию фиксированным префиксом
`/usr/bin/env HERDER_PROCESS_CONFIG=<path>` перед HTTP-бинарником. Это точный
типизированный вариант команды, не произвольный shell. После запуска
проверяются новый PID/InvocationID, путь и хеш HTTP-бинарника, фактическое
значение `HERDER_PROCESS_CONFIG` и хеши пары. Переменная
`HERDER_PROCESS_WORKER` в этом native HTTP-пути не используется: исполнитель
выбирается из проверенного поля `config.worker`.

Green и HTTP readiness не заменяют фактическую проверку process/resource
через настоящий авторизованный native-путь. Приватная приёмка исполнителя,
проверка исходной сборки и проверка установленного владельца/authority
остаются отдельными доказательствами; ответ OAuth challenge сам по себе
не доказывает готовность resource authority.

Обычная выкладка не может удалить enrollment или заменить существующие
node/store/authority/administrators/remote settings. Откат восстанавливает
только полный снимок ранее завершённой выкладки, включая точную команду и
выбор конфигурации. Это также позволяет вернуть прежний релиз без пары,
если именно такой снимок был сохранён. История и политика хранилища при
откате не удаляются.

## Раннер ChatGPT выкатывается отдельно

Адаптер ChatGPT и его страничные скрипты (`crates/herder/src/adapters/chatgpt/**`, в том числе `composer.js`) исполняет не
`herder-http`, а бинарь `herder_native_stdio`: `herder-http` запускает его четыре экземпляра (`chatgpt-maha`,
`chatgpt-pro100`, `chatgpt-maha-srv`, `chatgpt-pro100-srv`) из пути, который указан в профилях владельцев. Выкат
`herder-http` этот бинарь не заменяет. Поэтому после PR под `crates/herder/src/adapters/**` (и другого кода, который
собирается в раннер) нужен выкат раннера вместе с обычным unpaired-promote:

    cargo build --locked --release --bin herder_native_stdio --manifest-path crates/herder/Cargo.toml
    # положить в ~/herder-artifacts/browser-runners/<sha>/herder_native_stdio (не пишется группе и остальным)
    python3 deploy/fleet/rollout-rust-http.py ... --chatgpt-runner <путь> <старый sha256> <новый sha256> --apply

Проверка после выката: хэш работающих раннеров должен совпасть с собранным бинарём.

    python3 deploy/fleet/check-runners.py crates/herder/target/release/herder_native_stdio

Скрипт печатает `current` или `OLD` по каждому экземпляру и завершается с кодом 1, если какой-то раннер работает на другом
бинаре. Без этой проверки правка адаптера может неделями не попадать в прод, пока сторож в `herder-http` уже новый.

## Веб-UI: один каталог для nginx и herder-http

Публичный сайт (nginx) и herder-http читают один и тот же каталог
`/var/www/agent-herder-ui/current`: неизменяемый релиз `<sha>` и указатель
на него. Каталог принадлежит пользователю, который выкатывает (`roomhacker`), root не нужен. `dist/web-static` в
checkout, это символическая ссылка на `current` (herder-http по-прежнему стартует с
`--web-root .../dist/web-static`), отдельной копии статики больше нет.

UI ставит команда [`herder-rollout`](rollout.md) после рестарта (`crates/herder-rollout/src/ui.rs`): готовые файлы из CI
(артефакт `web-static`) ложатся релизом `/var/www/agent-herder-ui/<sha>` (0755/0644), его файлы остаются и в
`retained/assets` для уже открытых страниц, `current` переключается. Страница, которой не хватает собранного файла, не
ставится: остаётся прежняя. Ошибка этого шага видна строкой `attention:`, но выкат не
отменяет. На сервере UI не собирается. `herder-rollout back` возвращает и UI. Сам `rollout-rust-http.py` UI не трогает.
Вручную: `cd /var/www/agent-herder-ui && ln -s <прежний> .next && mv -T .next current`.

### Аренда места для сборок

`herder-rollout apply` берёт `build_lease.py`, установщик и политику `deploy/build-keeper/machines.json`
из того же коммита, что и новый herder. Ошибка этого необязательного шага — предупреждение, не
причина откатывать herder. Архивы каналов `dev` и `stable` несут те же файлы.
На server-100 установка включает обёртки обычных команд; на server-88, server-44 и машинах,
не указанных в политике, они отключены. Чужие файлы и ссылки в PATH не меняются.
Если `~/.local/bin/pytest` уже занят, обёртка ставится в `~/bin/pytest`;
для её работы `~/bin` должен быть раньше `~/.local/bin` в PATH.

В «Настройках → Сборки: ограничитель ресурсов» выключение убирает ссылки, которыми управляет
herder. Даже если ссылки не удалось обновить, новые вызовы идут сразу в настоящие программы:
сама обёртка читает `BUILD_LEASE_ENABLED` из `~/.config/agent-herder/herder.env` на каждом вызове.
Перезапуск не нужен. Программа работает и при остановленном herder. Страница «Ресурсы» и
`resource_status` читают одну и ту же книгу `~/.local/state/build-lease/book.json`, не меняя её.

## Сторож расписаний

Linux-релиз несёт TypeScript 5.9.3 и необходимые стандартные декларации рядом
с `herder-http`, в `typescript/lib`. Распаковку проверяет `SHA256SUMS`, а
staging и promote сверяют содержимое с манифестом релиза. Бинарник предпочитает
эту копию независимо от рабочего каталога. Для сборки из исходников без
комплекта по-прежнему можно задать `AGENT_HERDER_TYPESCRIPT_MODULE` или
использовать локальный `node_modules`. Node остаётся системной зависимостью.

После установки релиза на server-100 включите независимый пользовательский
юнит для каждого владельца, который исполняет расписания. В
`~/.config/agent-herder/cron-watch-<owner>.env` укажите
`WORKFLOW_STORE=/абсолютный/путь/state.workflows.json` (рядом с базой этого
владельца). Юнит берёт `NOTIFY_CENTER_EVENT_URL`, `NOTIFY_CENTER_TOKEN`,
`NOTIFY_CENTER_PROJECT` и `NOTIFY_CENTER_RECIPIENT` из `herder.env`. Токен
должен иметь право публиковать инциденты уровня `critical` для этой цели.
Адрес событий должен быть `https`, или `http` на этой же машине.

```bash
install -m 0644 deploy/systemd/herder-cron-watch@.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now herder-cron-watch@<owner>.service
journalctl --user -u herder-cron-watch@<owner>.service
```

Сторож не зависит от процесса Herder и читает атомарный файл автоматизаций
без записи. На пятиминутной границе при просроченных расписаниях он публикует
`herder.cron-stalled` в Notice Place. Повтор после сетевой ошибки использует
тот же ключ инцидента. Если вы вернулись к релизу без сторожа, уже запущенный
сторож может читать его файл; перед перезапуском юнита верните релиз с
`--watch-workflow-cron`.

Приёмка — только с отдельным хранилищем, расписанием раз в минуту и
изолированной Notice Place целью без эскалации на телефон и без уведомлений
владельцу. Запустите распакованный релиз из пустого рабочего каталога и
дождитесь запуска. Затем в этом экземпляре заставьте запуск Node возвращать
ошибку, не меняя сохранённый workflow. В журнале и диагностике автоматизации
должна появиться причина, а `next_fire_at_ms` должен остаться прежним.
Сверьте время наступления пятиминутного порога с квитанцией Notice Place.
Верните Node и проверьте, что тот же слот принят и диагностика очистилась.
