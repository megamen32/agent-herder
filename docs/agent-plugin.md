# The plugin for Codex and Claude Code

## Что увидит владелец

В `/hooks` у плагина одна команда: `hook.sh` с подписью **Пастух · Agent Herder**.
Плагин принимает начало и конец сессии, сообщение пользователя, вызов инструмента до и после
выполнения, начало и конец работы подагента и конец хода. Добавлять свои записи в настройки
Codex или Claude Code для отдельных частей не нужно.

- **Скрытые ключи** подменяют ключи в выводе на метки и раскрывают их там, где они нужны.
- **CI-метки** перед `Edit`, `Write` или применением патча подсказывают замену для путей с
  метками `frozen` и `remove`. Подсказка не запрещает правку. Если в дереве Git точно нет
  подходящей метки, хук молчит и не запускает сканер.
- **Вопрос в конце хода** один раз уточняет судьбу открытого пункта.
- **Правило аккаунта** сверяет проект с общим списком `worker-models.json`, как при раздаче.
- **Контроль длинного цикла** повторяет подсказку ТРАЗ на каждом 25-м вызове без сообщения
  пользователя. Новое сообщение обнуляет счётчик.
- Внешние части (например, Graphify и сводка памяти в начале чата) добавляются в настройки
  пастуха, а не в плагин. Настройки и изменения частей не требуют снова подтверждать плагин.

Без локальной службы команда печатает `{}`. На Linux она находит её через пользовательский
systemd, на Mac — через запущенную службу launchd `com.bezrabotnyi.herder`. Каждый обработчик
работает до своего предела времени. Явный отказ называет часть, подсказки складываются, а
неисправная часть не мешает остальным. Время, длительность и сбой последнего запуска видны в API.

## Keys in what a tool prints

The shapes are a copy of BezHands' `found_key_shapes.json`; change them there. The keys behind the marks lie in
`$XDG_RUNTIME_DIR/agent-herder-found-keys.json` on Linux (in tmpfs), or the private per-user
`$TMPDIR/agent-herder-found-keys.json` on macOS. Neither location is used for logs or the panel.
Then a tool call with an old mark is refused and says to read the place again. In doubt the text stays visible.

Herder's `session_messages` read and `session_export` native snapshot also use this store. The
archived file, inline bytes, digest and archive checksum describe the masked snapshot, not the
original transcript. If the mark store is unavailable, these reads still hide recognized keys,
but without a mark that works in commands; retry after restoring `$XDG_RUNTIME_DIR`.

OpenCode 2 has a plugin of its own, one file without anything around it: copy
`integrations/opencode/agent-herder-keys.js` to `~/.config/opencode/plugins/`. It asks the running herder the same
questions and hides keys in failed calls and in scripts of code mode too. The path of the
file under `plugins` in `opencode.json` is not enough: a configured path must be a directory. OpenCode 1 is not covered.

The same OpenCode 2 plugin delegates check-watcher admission for Herder hand-out
chats to the running Herder binary. The binary and the installed copy of this plugin
must both contain the change; the Herder binary rollout alone does not update the
OpenCode plugin. See the [CI watch acceptance note](hand-out-background-wake-baseline.md).
The same prerequisite applies to CI-mark advice. OpenCode admits the notice before
the edit and shows it to the model on the next step of the current turn. It does
not start a new model turn to deliver it.

Checked 28.12.2026 on Codex 0.170 and 0.180, Claude Code 2.1.358 and OpenCode 2.6.7 with a made-up model behind them.
What the harnesses do not allow:

- Claude Code: a hook cannot change the result of a command that **failed**, so a key printed by it is visible.
- Claude Code compares `old_string` of `Edit` with the file before the hook runs, so an edit of the very line with the
  mark is refused. A command, `Write`, or a mark in `new_string` alone works.
- Codex hides a result everywhere only by `decision: "block"` with a reason; `continue: false` leaves it visible inside
  a script of code mode. So a result with a hidden key comes without its exit code, and in such a script the call throws an
  error that holds the text. The text says that the call has run.

## Install

```sh
codex plugin marketplace add megamen32/agent-herder
codex plugin add agent-herder@agent-herder

claude plugin marketplace add megamen32/agent-herder
claude plugin install agent-herder@agent-herder
```

| | After installing | After an update of the plugin |
|---|---|---|
| Codex | confirm the hooks once in `/hooks`; they do not run before | confirm them again: any changed file, even the version number, takes the confirmation away |
| Claude Code | works from the next session | works |

So the plugin holds only what never needs to change. The answers live in herder and come with its rollout,
without a new confirmation. Do not put anything into the plugin that changes often, skills included. An administrator
of a machine can spare its users the confirmation with managed hooks in Codex's `requirements.toml`.

## Настройка частей и перенос

Пастух читает `~/.local/state/agent-herder/plugin-hooks/settings.json` при каждом вызове.
Пример для Graphify: замените `/home/example` на домашнюю папку этой машины и оставьте только
команды, установленные для ваших профилей.

```json
{
  "external": [
    {
      "id": "graphify",
      "title": "Граф проекта",
      "description": "Применяет настройки Graphify перед запуском команды.",
      "profile": "codex",
      "events": ["PreToolUse"],
      "matcher": "Bash",
      "timeoutMs": 1500,
      "command": ["/home/example/.local/bin/graphify", "hook-check"]
    }
  ]
}
```

Для установок Claude Code настройте таким же образом `hook-guard search` с `matcher: "Bash"` и
`hook-guard read` с `matcher: "Read|Glob"`, с отдельными `id` и `profile: "claude"`.
Команда — массив аргументов с абсолютным путём к программе. Пастух передаёт ей JSON события
на stdin и читает один ответ в формате хука или пустой stdout. Отказ — явное решение в JSON
при успешном завершении процесса; ненулевой выход и повреждённый ответ считаются сбоями.
Время — 1–3000 мс на часть и не больше 6 секунд на подбор ответов на событие (2 секунды для
`SessionEnd`). При необходимости `accountPlaces` задаёт для профиля имя места из
`worker-models.json`: ключ — абсолютный путь к каталогу профиля или имя `codex`/`claude`.
Для `codex` по умолчанию это `codex-local`.

Встроенная часть `memory-brief` («Память проекта в новом чате») срабатывает на
существующем `SessionStart`. В Codex она добавляет сводку проекта и `common/` из общей
памяти. Для Claude Code она сначала связывает папки памяти текущего профиля. Если
Claude может загрузить проектный `MEMORY.md` по этим ссылкам, часть добавляет только
`common/`. Локальная непустая папка, файл или чужая ссылка сохраняются: в этом случае
сводка включает проект. При сбое или по истечении двух секунд чат продолжится без сводки.

Часть ограничена 8 000 символов, а объединённый контекст `SessionStart` для
Claude Code — 9 999. В разделе частей хуков можно выключить `memory-brief`, не
отключая другие части. Это не удаляет ссылки на память, которые Claude Code
использует сам. Обновлять плагин или добавлять новые хуки в настройки не нужно.

1. Обновите службу пастуха и плагин. В Codex подтвердите **все** записи плагина в `/hooks`.
   В Claude Code включите плагин в пользовательском профиле. До переноса пастух уступает
   обнаруженным старым командам того же профиля, так что один вызов не выполняет обе копии.
2. Закройте старые сессии этого профиля: уже запущенные клиенты могут держать старый набор
   хуков в памяти. Запустите команду от пользователя профиля, с теми же `CODEX_HOME`
   или `CLAUDE_CONFIG_DIR` и теми же `codex`/`claude` в `PATH`, что у клиента.
3. Выполните `herder-http --hook-move codex` или `herder-http --hook-move claude`. Перед записью
   команда проверяет, что `hooks/list` вернул доверенный плагин для каждого события Codex,
   или что `claude plugin list` видит включённую пользовательскую установку. Затем проверяет
   работу нового хука через локальную службу. Она никогда не записывает `trusted_hash`.
   Для Claude Code повторите команду для второго файла, если в `settings.local.json` остались
   записи. Настройки проекта и управляемые профили команда не переписывает.
4. Для возврата выполните ту же команду с `--undo`. Прежние байты хранятся в
   `*.agent-herder-move.json`. Откат не перетирает изменения, сделанные после переноса.

Чужие записи не меняются. Перенос снимает вызовы старого `shared_session_register.sh`, не
трогая журнал, его каталог и скрипты. Не удаляйте установленные старые файлы, пока нужен откат.
Пастух больше не запускает старую программу ТРАЗ после снятия её записей; он не редактирует
репозиторий ТРАЗ и ничего не удаляет со станций при переносе настроек.

### API панели

`GET /api/hooks` включает `plugin: {parts, warnings}`. Эти же данные доступны на
`GET /api/hooks/parts`. Для `POST /api/hooks/parts/{id}` тело:
`{"source":"owner","enabled":false}`. `lastRun` содержит `at`, `event`, `durationMs` и
`fault` (`null` в отсутствие сбоя). Выключенная часть не запускается и не обновляет `lastRun`.
Старые переключатели `/api/hooks/prohibitions` не меняют состояние этих частей.

## Why it is built this way (checked 28.12.2026)

- [Agent Plugins](https://agent-plugins.org/specification) 1.1 standardises hooks, but Codex 0.170 and 0.180 refuse a
  root `plugin.json` of 1.1, and with a root manifest of 1.0 Codex 0.170 loads no hooks at all. Both load
  `.codex-plugin/plugin.json` with `hooks/hooks.json`, and Claude Code loads the same hook file beside
  `.claude-plugin/plugin.json`. When Codex accepts 1.1, one root manifest can replace the two.
- No MCP server inside. The address and the sign-in belong to the machine, and Claude Code
  [prefers a plugin's server](https://code.claude.com/docs/en/mcp.md) to a claude.ai connector with the same address:
  a server without a sign-in would hide the one that works.
- No skills inside: every edit of a skill would switch the hooks off in Codex until somebody confirms them again.

## Сверка списка незавершённых дел Claude Code

Раньше `/api/unfinished` и список целей по отдельности заново читали до 300
свежих Claude JSONL. В сохранённой трассе server-100 один поток `herder-http`
открыл ровно 300 разных Claude JSONL за один проход. Это соответствует
обходу `adapters/unfinished/claude.rs`; не все остальные чтения Claude
(например, учёт токенов, который уже хранит смещения) относятся к этому обходу.

Теперь оба списка используют один кэш. Claude Code сообщает через уже
установленный плагин о `Stop` и успешных `PostToolUse` для `TodoWrite`,
`TaskCreate` и `TaskUpdate`. Хук оставляет отметку с путём, не читает историю и
не меняет ответ плагина. При следующем обновлении списка Herder проверяет только
отмеченные файлы. Без плагина, после пропущенного хука или после переноса файла
список поправит сверка: она проверяет метаданные, а содержимое читает только у
изменившихся или новых файлов в окне из 300 последних. Первый запрос после
старта собирает исходное состояние. Фоновых обходов не добавлено.

Стартовый интервал сверки — 5 минут, вместо обхода при каждом обновлении
минутного кэша списка. Меняется без рестарта в существующем
\`harness-runtime-settings.json\` (обычно
\`~/.local/state/agent-herder/autopilot-live/harness-runtime-settings.json\`):

\`\`\`json
{ "claudeTranscriptReconcile": { "periodSeconds": 300 } }
\`\`\`

Допустимы 60–3600 секунд. Herder проверяет срок при обновлении списка: если
список никто не читает, сверка не запускается. В панели владельца
\`GET /api/diagnostics/claude-reconcile\` показывает последний проход, а журнал
пишет строку \`claude_transcript_reconcile\` на каждый проход. \`missed_changes\` —
сколько файлов в рабочем окне добавилось, изменилось или исчезло без обновления
по хуку. Это счётчик файлов, не строк JSONL и не вызовов инструментов; один файл
с несколькими правками считается один раз. При первом проходе и при ошибке
значение \`null\`, не ноль. Рядом видны \`event_changes\`, \`transcripts_read\` и
\`bytes_read\`. Если сверка регулярно находит пропуски, сначала проверьте
наличие плагина в активных профилях, затем при необходимости сократите интервал.
Если пропусков нет, а сверка дорога, интервал можно увеличить.
