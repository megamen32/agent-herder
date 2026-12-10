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

Parent callbacks first use `claude -p --cloud <session-id>` with the profiles in
`HERDER_CLAUDE_WEB_CONFIG_DIRS`. The browser is tried only when the CLI cannot
find or reach that session and the config has either that exact session-id key
or a previously discovered session-to-project binding.

`project: true` opts a named route into discovery. Herder stores the resulting
session-to-project binding beside `tab_state_file` as `<tab-state>.routes.json`,
so later callbacks do not require that discovery tab to remain open and older
Herder versions can still read the unchanged tab-state format. Exact session-id
route keys remain isolated and supported. Legacy `"*"` entries are deprecated
and ignored with a one-time warning; they never receive callbacks.

For the first callback, keep a tab for that cloud session open under the
configured project. If the CLI cannot find the session, Herder matches the
complete session ID in that tab URL, stores the binding, and only then uses the
project's browser route. A project tab without the exact session ID is ignored.

Discovery only reads tab metadata. Herder never claims or types into the
owner's tab; messages are sent through its separately remembered inactive tab.
No match, or more than one matching project, fails the callback loudly rather
than choosing a project arbitrarily.
