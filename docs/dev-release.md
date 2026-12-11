# Короткий dev-release контур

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

Перед promote кандидат должен быть потомком установленной ревизии и входить
в origin/main. Готовность MCP подтверждается ответом native tools/list от нового
процесса с настроенными Host и Origin, а не только статусом systemd. Это
локальная проверка приложения; внешний прокси проверяется отдельно.
Rollback между Rust-релизами восстанавливает сохранённые node-config и
drop-in целиком; текущие параметры origin, порта и профилей их не заменяют.
Без полного снимка откат не выполняется.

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
Локальный FIFO ResourceLease остаётся обязательным: используйте фактический
неизменяемый `--lease-client`, его `--lease-client-sha` и
`--lease-client-sha256`. Проверки merged-main, текущей ревизии и отката
также сохраняются.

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
