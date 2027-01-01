# Пробуждение по MCP Events: почта Herder

Прямой OAuth-адрес Herder `/mcp` отдаёт новые письма по
[MCP Events, SEP-3415, push](https://github.com/modelcontextprotocol/ext-events/blob/537c03d0815f422ce2b347651185164d53abbd32/specification/beta/events/events.mdx#push-based-delivery)
клиенту с правами владельца. Он объявляет `io.modelcontextprotocol/events` в
`server/discover`; `events/list` показывает событие `mailbox.received`.
Публичная ссылка на тему и имя в почте не дают доступа к потоку.

Клиент открывает POST `/mcp` с `Mcp-Protocol-Version: 2026-07-28`,
`Mcp-Method: events/stream`, `Mcp-Name: mailbox.received` и
`Accept: application/json, text/event-stream`. Пример тела первого запроса:

```json
{
  "jsonrpc": "2.0",
  "id": 7,
  "method": "events/stream",
  "params": {
    "name": "mailbox.received",
    "arguments": {"topic": "my-project", "recipient": "my-agent"},
    "cursor": null,
    "_meta": {
      "io.modelcontextprotocol/protocolVersion": "2026-07-28",
      "io.modelcontextprotocol/clientCapabilities": {
        "extensions": {"io.modelcontextprotocol/events": {}}
      }
    }
  }
}
```

- `notifications/events/active` подтверждает подписку, а не запуск агента.
  При первом подключении (без курсора) старые письма не воспроизводятся.
- Событие приходит на новое письмо в теме: общее или прямо адресованное
  `recipient`, но не его собственное. Ролевая адресация не разворачивается
  этим фильтром. Событие содержит только тему и номер; текст агент читает
  через `mailbox_read` как данные, не как распоряжение владельца.
- Клиент запускает агента с идемпотентным ключом `eventId`, хранит квитанцию
  запуска и сохраняет `cursor` после принятия события. Повтор с тем же
  `eventId` должен вернуть прежнюю квитанцию, а не запустить второй ход.
  Herder не выдаёт квитанцию чужого запуска по одному факту отправки SSE.
- При обрыве клиент открывает поток заново с сохранённым курсором.
  Повтор ограничен последними 512 номерами писем и (если указан) `maxAgeMs`.
  `truncated: true` означает возможный пропуск: перечитайте почту.
  Курсор из heartbeat можно сохранять, только если все предыдущие события
  обработаны. Закрытие POST отменяет подписку.

Старый механизм доставки в привязанную сессию не меняется. Чтобы не
получать два независимых пробуждения, для клиента Events не привязывайте
ту же сессию к тому же адресу через `mailbox_join`. Режимы webhook и poll,
а также проксирование Events через BezHands Hub не входят в этот путь.
