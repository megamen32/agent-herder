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

<!-- coderabbit-ai-generated:v1 -->

<!-- coderabbit-ai-generated-section:v1:e6f0910a4b2eb1dcd1889e63864632c900b7e78957e863f8e838e5cab78a2a4e -->

## Set up a project binding

For a named route with `project: true`, open the target cloud session in the
configured browser profile. Its tab URL must be under the project's
`url_prefix` and contain the exact `session_…` ID. From the repository root,
run the following as the service user with the same browser config and state
paths used by callbacks:

```sh
HERDER_BROWSER_CHAT_CONFIG=/path/to/browser-chat.json \
  cargo run --locked --manifest-path crates/herder/Cargo.toml \
  --example browser_chat_send -- --discover session_01Example
```

Run discovery before retrying a callback that reports
`cloud_session_not_found` for a project without a binding. Discovery only
lists tabs. It saves a binding when exactly one configured project matches,
and exits with an error if no project matches, several match, or the binding
cannot be saved. It does not call the Claude CLI, claim a tab, or send a message.

The binding is stored at `<tab_state_file>.routes.json`. When `tab_state_file`
is omitted, this is `<browser-config>.tabs.json.routes.json`. After discovery
succeeds, the original browser tab can be closed. Callbacks use a separate
inactive tab for delivery. If the route's browser ID or URL prefix changes,
run discovery again.

Exact session-id route keys do not need discovery. Legacy `"*"` entries are
ignored with a one-time warning; they never receive callbacks.


<!-- /coderabbit-ai-generated:v1 -->