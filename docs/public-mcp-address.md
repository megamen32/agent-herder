# Публичный адрес MCP через BezHook

Это настройка для оператора, у которого уже есть HTTPS-имя и сертификат.
Она не заказывает домен, не выпускает сертификат и не включает публикацию
на свежей установке. Пастух использует туннель BezHands, не поднимает свой
FRP-клиент и не переходит на HTTP при ошибке.

## Как подготовить узел

1. Установите BezHook с подкомандой `tls`: контракт появился в
   [BezHands #222](https://github.com/megamen32/bezhands/pull/222), ветка
   `release/1281`. Проверьте `bezhook tls --help`: ранее поставлявшийся
   выпуск эту подкоманду не поддерживает. Не подменяйте её старой командой
   `bezhook <порт>`: она публикует HTTP.
2. Запустите `herder-http` на loopback (например, `127.0.0.1:8787`) с
   `--public-origin https://<ваше-публичное-имя>` и без `--auth-config`, чтобы
   включить встроенный OAuth. Настройте
   [проверку SSO владельца](rust-http-auth.md#access-modes) для того же имени.
   При смене origin меняется OAuth issuer: существующему клиенту нужно
   подключиться заново.
3. Поднимите **на той же машине** TLS-терминатор на отдельном loopback-порту,
   например `127.0.0.1:8443`. Используйте доверенный клиентами сертификат для
   точного публичного имени. Оставьте ключ на узле. Публикуйте только
   `/mcp`, обе формы `/.well-known/oauth-protected-resource` и
   `/.well-known/oauth-authorization-server` (с суффиксом `/mcp` и без него)
   и маршруты `/oauth/{register,authorize,consent,token,revoke}`. Не
   проксируйте весь кабинет, панель или `/api/*`: встроенный OAuth MCP
   защищает `/mcp`, а не весь HTTP-процесс.

Пример отдельного HTTPS-входа **только для MCP**, где `server_name` и
сертификат заменяются своими. Панель оставьте на её обычном входе с
собственной защитой SSO.

```nginx
server {
    listen 127.0.0.1:8443 ssl default_server;
    server_name tls-myherder.t.became.bezrabotnyi.com;
    ssl_certificate /protected/public/fullchain.pem;
    ssl_certificate_key /protected/public/privkey.pem;
    access_log off;

    location ~ ^/(mcp|\.well-known/oauth-(protected-resource|authorization-server)(/mcp)?|oauth/(register|authorize|consent|token|revoke))$ {
        proxy_pass http://127.0.0.1:8787;
        proxy_http_version 1.1;
        proxy_set_header Host $http_host;
        proxy_set_header X-Forwarded-Proto https;
        proxy_set_header X-Forwarded-Email "";
        proxy_set_header X-OpenCode-Session "";
        proxy_buffering off;
        proxy_read_timeout 1h;
    }
    location / { return 404; }
}
```

## Выбор входа

| Вход | Что настроить | Кто видит содержимое |
| --- | --- | --- |
| Наше реле | Возьмите выделенное имя `tls-<метка>.t.became.bezrabotnyi.com`. В окружении `herder-http` задайте `AGENT_HERDER_BEZHOOK_TLS_PORT=8443`. Общий SNI-маршрут и резервирование имени должны быть включены в BezHands. | Реле видит имя (SNI) и сетевые метаданные, не HTTP. |
| Свой FRP | Направьте имя напрямую на свой `frps` с включённым `vhostHTTPSPort`. Задайте те же `--public-origin` и `AGENT_HERDER_BEZHOOK_TLS_PORT`, а также `AGENT_HERDER_BEZHOOK_CONFIG=/protected/bezhook.toml`. В закрытом файле укажите один `endpoints = ["frps.example.net:7000"]` и `token = "…"`; суффикс и публичный порт берутся из origin. | Реле видит имя и метаданные, не HTTP. |
| Cloudflare | Подключите свой **именованный** Tunnel с постоянным hostname и направьте его на такой же ограниченный MCP-вход. Укажите hostname в `--public-origin`, не задавайте `AGENT_HERDER_BEZHOOK_TLS_PORT`. Quick Tunnel со случайным адресом не подходит. | Cloudflare завершает TLS и может читать запросы, ответы и токены. |
| ngrok | Используйте уже выделенный фиксированный hostname и защищённый MCP-вход; тот же `--public-origin`, без `AGENT_HERDER_BEZHOOK_TLS_PORT`. | Обычный HTTPS endpoint ngrok завершает TLS и может читать запросы, ответы и токены. |
| Готовый HTTPS-адрес | Укажите его в `--public-origin` и направьте только разрешённые маршруты на локальный Herder. Не задавайте `AGENT_HERDER_BEZHOOK_TLS_PORT`. | Зависит от того, где завершается TLS. |

В управляемом режиме `herder-http` ищет `bezhook` в `PATH`, либо берёт
исполняемый файл из `AGENT_HERDER_BEZHOOK_BIN`. Старые переменные
`BEZHOOK_*` и домашний `.bezhook.toml` не переключают управляемую публикацию
на другой вход. После завершения процесса Herder повторяет регистрацию
того же имени и того же порта; фиксированный адрес не меняется. Для
нашего реле сохраняйте папку `~/.agent-herder/bezhook/tls-<метка>`
между перезапусками. После аварии повторная регистрация может ждать
истечения предыдущей аренды — это ограждение BezHands, не основание
менять URL. Не храните FRP-токен в параметрах командной строки.

В настройках MCP адрес показывается отдельно от состояния регистрации.
Подтверждение BezHook означает, что на входе предъявлен тот же сертификат,
что локально. Оно **не** означает, что клиент доверяет этому сертификату,
что SSO настроен или что клиент уже выполнил ход.

## Приёмка на чистом узле за NAT

- Снаружи проверьте, что `/mcp` без токена отвечает `401` и указывает на
  discovery того же origin, а `/api/settings` и корень на входе возвращают
  `404`. Подключите ChatGPT или claude.ai, пройдите SSO и выполните один ход.
- Запишите сетевой трафик на **изолированном** реле при запросе с уникальной
  тестовой меткой. В записи виден SNI, но нет HTTP-заголовков, токена или
  метки в открытом виде; сохраните только безопасный результат проверки.
- После штатной остановки и перезапуска проверьте тот же URL. Повторите на
  своём `frps` и на именованном Cloudflare Tunnel; для Cloudflare не
  заявляйте сквозной TLS.

Доступ двух пастухов по ключу meshd не требует публичного HTTPS. Этот
вход предназначен для клиентов, которые принимают только URL.
