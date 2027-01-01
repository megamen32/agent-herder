# Ремонт инцидентов Notice Place через общий список

По-прежнему включается настройкой состояния \`config.enabled\` воркфлоу
\`np-repair\`. Единственный обслуживаемый проект — \`fleet-health\`; его каталог
в \`config.projects\` — \`/home/roomhacker/ServersAdministartion\`, тема списка —
\`serversadministartion\`. \`config.handOutWorkflow\` нужен, только если
расписание раздачи сохранено под именем, отличным от \`hand-out\`.
Старый \`config.route\` больше не выбирает модели: и раздача, и резерв берут
разрешённые места из настроек проекта.

Один \`job_id\` Notice Place — одно дело \`np-repair-<job_id>\`, даже для массового
сбоя. Размеры: диагностика S, выбранный ремонт M, продолжение L. Продолжение
передаёт сведения и ссылки на предыдущую сессию, но не навязывает её модели
из старого запуска. Пастух продлевает аренду, передаёт ответы владельца именно
сессии этого дела и отправляет результат из \`result\` обратно в Notice Place.
Карточку инцидента закрывает только проверка источника, не ответ исполнителя.

Если раздача отключена или не смогла отправить дело, пастух отменяет
незанятое дело и использует резервную прямую сессию. Для \`critical\` и
\`emergency\` резерв срабатывает также после трёх минут без взятия; остальные
инциденты ждут обычной очереди. Если сообщение могло уйти, резерв не
стартует параллельно. Запреты проекта и пределы моделей действуют и в резерве:
\`urgent\` не передаётся.

Dots не получают эти дела, пока не подтверждён доступ Dots к машинам
инцидентов. Для приёмки после выкладки достаточно одного реального или
изолированного учебного инцидента: по одному \`job_id\` сверить дело
\`np-repair-<job_id>\` со взятием \`herder-hands-…\` в теме проекта. В учебной
проверке не уведомлять владельца и не использовать телефон.


## Обновление копии запретов

Для обновления копии Notice Place в обычных claim и heartbeat настройка
`config.workerModelsFile` должна указывать на абсолютный канонический путь
к файлу `worker-models.json` действующего ChannelStore этого Пастуха.
Используйте фактический `ChannelStore::root()/worker-models.json` при
настройке воркфлоу; не подставляйте предполагаемый путь по HOME.
Доверенный exec запускается с очищенным окружением и не знает
`AGENT_HERDER_CHANNEL_DIR` сервиса.

В запрос включаются только поля запретов проекта, места, имена провайдеров,
привязки аккаунтов и отключённые модели. Значения из `accounts`, заметки
и посторонние поля не отправляются. Если файл не настроен, недоступен,
изменился во время чтения, неразбираем или весь JSON запроса превышает
128 000 байт UTF-8, копия опускается. Исходный claim или heartbeat
отправляется без изменений, аренда не теряется из-за обновления копии.

Это только обновление копии, а не разрешение на запуск. Существующий
`ask` может поставить запуск в очередь слота, повторить отказ или
перейти к другому месту. Проверка heartbeat с `start` перед вызовом
`ask` не гарантирует проверку именно перед фактическим запуском.
Для полной приёмки нужен отдельный контролируемый допуск в точке
нативного старта с точными job, request_key, instance и model,
с обработкой refused/unknown без запуска. До него обновление копии
не является основанием для включения прямого резерва.

## Native start admission: source-only, off by default

`nativeAdmission` requests an opted-in Notice Place claim through the
companion Notice Place pull API. The per-claim locator scopes the reserved
named ask for both `hand-out` and the reserve, and survives workflow replay.
It contains no worker token. A missing or malformed locator is not a legacy
permission. A guarded hand-out cannot re-open on an admission denial or try
a Dot, route fallback, schema correction, idle nudge or a raw owner-reply
send. An interrupted reserve isn't started by a replacement workflow;
the original durable delivery arm handles query-only readback. Operator
replies remain at Notice Place; the guarded Herder path does not forward
them through its unguarded generic delivery API.

Only process composition can install `noticeplace_native::Ports`. It must
allowlist the audited compiled source digest (including composed blocks)
under `hand-out` and/or `np-repair`, use the exact claim worker identity
through `NoticePlaceAuthority` at the trusted fixed HTTPS origin, and
provide a `NativePort`. The port prepares native sessions without a model
call. It uses `Boundary::invoke` after the queue and final verified route
selection for every actual call, including native retries or tool loops. It
keeps stable invocation ordinals for replay. `start_once` is a one-shot
boundary, not a queue, multi-call turn, or transport with hidden retries.
No generic AHAP prompt send, CLI turn or fleet send is a substitute: those
transports cannot fence the eventual model invocation. If the check or
readback capability is missing the guarded invocation doesn't start.

The workflow neither changes the model catalog nor substitutes a provider
or model. The checked path is only for the existing explicit OpenCode
`minimax-coding-plan` route. Tests use an isolated fake native port/authority.
No installed OpenCode adapter, service, workflow configuration or provider
is changed. Keep this off until the exact linked PRs are green and a native
provider boundary has been separately installed and authorized.
