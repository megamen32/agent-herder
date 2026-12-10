# claude.ai parent callback routing

Set `HERDER_BROWSER_CHAT_CONFIG` to a JSON file whose `routes` keys are stable
project names and whose `url_prefix` values identify the corresponding
claude.ai project pages:

```json
{
  "stdio_command": ["node", "/opt/bezbrowser/cli.mjs", "stdio"],
  "routes": {
    "main": {
      "project": true,
      "browser_id": "main-profile",
      "url_prefix": "https://claude.ai/code/project/chan_main",
      "composer_label": "Write your prompt to Claude"
    },
    "telegram": {
      "project": true,
      "browser_id": "telegram-profile",
      "url_prefix": "https://claude.ai/code/project/chan_tg",
      "composer_label": "Write your prompt to Claude"
    }
  }
}
```

`project: true` opts a named route into discovery. On the first callback from a
session, Herder lists those browser profiles and matches the session id in an
open tab URL under that project's `url_prefix`. It stores the resulting
session-to-project binding beside `tab_state_file` as `<tab-state>.routes.json`,
so later callbacks do not require that discovery tab to remain open and older
Herder versions can still read the unchanged tab-state format. Exact session-id
route keys remain isolated and supported. `"*"` remains the last fallback when
explicitly configured.

Discovery only reads tab metadata. Herder never claims or types into the
owner's tab; messages are sent through its separately remembered inactive tab.
No match, or more than one matching project, fails the callback loudly rather
than choosing a project arbitrarily.
