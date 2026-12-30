# The plugin for Codex and Claude Code

`plugins/agent-herder` hands three events of a session to the herder that runs on the same machine
(`agent-herder.service` of the user): it starts that herder's program as `herder-http --hook` and passes the
harness's JSON on. Without herder it says nothing and never stands in the way. A call takes about 13 ms besides
what herder does with it (server-100, 28.12.2026). `application/harness_hook.rs` decides what to answer:

- `Stop`: a session that still has an item in work is asked once whether it is finished or what it waits for
  ([coordination](system/coordination.md));
- `PostToolUse`: a key in what a tool prints (`sk-…`, `ghp_…`, a private key, `Bearer …`) becomes the mark
  `<secret:found-KIND-ID>`;
- `PreToolUse`: in a command, and in arguments beside a file path, the mark becomes the key again. A mark nobody
  knows never reaches a file. Anywhere else, such as in a letter, a mark stays a mark.

## Keys in what a tool prints

The shapes are a copy of BezHands' `found_key_shapes.json`; change them there. The keys behind the marks lie in
`$XDG_RUNTIME_DIR/agent-herder-found-keys.json`: in memory, for this user only, gone after a restart of the machine.
Then a tool call with an old mark is refused and says to read the place again. In doubt the text stays visible.

OpenCode 2 has a plugin of its own, one file without anything around it: copy
`integrations/opencode/agent-herder-keys.js` to `~/.config/opencode/plugins/`. It asks the running herder the same
questions and hides keys in failed calls and in scripts of code mode too. The path of the
file under `plugins` in `opencode.json` is not enough: a configured path must be a directory. OpenCode 1 is not covered.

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
