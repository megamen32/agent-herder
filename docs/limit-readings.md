# Limit readings from files

Some subscriptions are served by a machine whose API herder cannot read. A small job outside herder copies only their figures into `~/.local/state/agent-herder/limit-readings/<name>.json` (or `$AGENT_HERDER_LIMIT_READINGS_DIR`); herder joins each account to the plan of its provider as `file-<id>`.

```json
{"observed_ms": 1798515306077, "provider": "codex", "accounts": [{"id": "pro100", "plan_type": "prolite",
  "windows": [{"window": "weekly", "limit_window_seconds": 604800, "used_percent": 4, "reset_at": 1799105201, "observed_ms": 1798515306077}]}]}
```

1. `observed_ms` at the top (unix milliseconds) is when the file was written: older than 10 minutes or more than a minute in the future, and the file is ignored.
2. `reset_at` is in unix seconds; an ended window is dropped. A window observed more than 10 minutes ago is dropped too, except a week that has not ended.
3. At most 16 regular files of 16 KB are read; broken, too big or stale files count as absent, with one journal line when a file's state changes.
4. An account herder reads directly in the same pass wins when plan and `reset_at` (within 10 minutes) match, so no account appears twice.
5. The plan's headline (`used_percent`, `windows`, `pool`) stays as read; only `accounts` grows.

An account may carry `"email"`: herder keeps it for the owner's page and shows it nowhere else.

## Names and e-mails

`<state>/account-names.json` (0600, `application/account_names.rs`) holds whose account is whose: `emails` by source (sign-in tokens of Codex and OpenCodex, OpenCode's labels, OmniRoute's connections, these files), replaced whole at each reading, and `aliases`, the owner's own names by account id (`codex:maha`, `glm:key-…`). One name everywhere: the chat list, «Лимиты», the panel on hover and `discover_model_quotas`: the owner's own, else the one of the proxy or of OpenCode. E-mails are told only by `GET /api/account-names`, behind the owner's own sign-in; `PUT {id, alias}` renames, an empty alias removes the name.

GLM and MiniMax are read with every key in OpenCode's table `credential`; the one in use comes first. A named key that cannot be read stays on the page with the reason.

## Requests of a proxy

`limit-readings/requests/*.jsonl` holds copies of a proxy's request log, one line per request, appended by the same kind of job. A proxy that serves several accounts is the only one that knows which account answered; herder matches its lines with the requests the harnesses recorded (same token counts, at most 15 minutes apart) and so learns the session.

```json
{"account": "maha", "label": "main", "reset_at": 1799105050}
{"account": "maha", "client": "opencode", "conversation": "ec18…", "model": "gpt-6.3-astra", "at_ms": 1798515306077, "tokens": [606, 994, 48127, 0], "refused": ""}
```

1. The first kind names an account: `label` is its prefix in OpenCode model ids, `reset_at` the end of its week, by which direct Codex requests are recognised.
2. `tokens` are input without cached, output, cache read, cache write. `refused` is the error code of a request that was not answered.
3. herder keeps single requests for 15 days in `limit-history.sqlite`. Files are read from where the last pass stopped; delete old ones when they are 15 days old.

`discover_model_quotas` with `account` answers from this (without it, `accountUse` holds the same in brief for every named account, because ChatGPT keeps an old tool list for days and drops arguments that are new): projects, sessions, models, how the work was started, refusals and the share of the week. That share is worked out from API prices: 1 % of the week of the 20x plan is $22.1 of GPT-6.3 Astra or $10.3 of GPT-6.2 Sol (measured 28.12.2026, 29 steps); other models are counted like Astra and named in `notes`.

Расход Claude Web по проектам и тредам: [как читать и что менять](claude-web-usage.md).

## Подписки GLM в OpenCode

OpenCode не перебирает сохранённые ключи одного провайдера по остатку. Не меняйте
его активный ключ ради раздачи: отдельный `provider` ID позволяет выбрать
аккаунт моделью, не затрагивая открытые сессии.

1. Прочитайте квоты ключей отдельно. Herder читает GLM из таблицы
   `credential` OpenCode без изменений хранилища и сворачивает одинаковые ключи.
   Аккаунт из настроек, чей ключ отклонён или остался без подписки, дел не получает,
   а в настройках раздачи написано почему; ключ не удаляется.
2. Перед изменением сделайте закрытые копии обоих файлов: `opencode.jsonc`
   и `worker-models.json`. Для каждой действующей подписки добавьте в
   `opencode.jsonc` запись в `providers` с собственным ID вида
   `zai-coding-plan-herder-<метка>` (или `zhipuai-coding-plan-herder-<метка>`).
   Укажите её модели с настоящими upstream ID, совместимый пакет и адрес
   Coding Plan своего региона. В `settings.apiKey` укажите только
   `{file:/absolute/path/to/key}`: сам ключ храните в отдельном файле с
   правами 0600, не в репозитории и не в журнале.
3. В `worker-models.json` для логического провайдера места (например,
   `zai-coding-plan`) задайте `accounts[имя][провайдер]` равным непрозрачному
   `backend_id` этого ключа из ответа квот. В
   `accountProviders[имя][провайдер]` задайте отдельный ID OpenCode.
   В `accountPlaces["glm/имя"]` задайте `экземпляр/отдельный-ID`.
   Если нужны два одновременных дела на разных ключах, задайте
   `accountParallel[имя]: 1` для каждого.
4. Место GLM остаётся логическим. Herder выбирает конкретный аккаунт по общей
   рисочке, без запасного перехода на активный ключ. При откате восстановите
   обе копии; состояние активных ключей OpenCode менять не надо.
