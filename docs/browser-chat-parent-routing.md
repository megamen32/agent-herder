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

<!-- coderabbit-ai-generated:v1 -->

<!-- coderabbit-ai-generated-section:v1:8a867b1c6406b2bc907bed5bdd3a3e57086f2c64b6534ec5ea933502177b9ede -->

Parent callbacks first use `claude -p --cloud <session-id>` with the profiles in
`HERDER_CLAUDE_WEB_CONFIG_DIRS`. If the CLI cannot find or reach that session,
Herder can use an exact session route or a verified session-to-project binding.
If neither exists, Herder looks for the complete session ID in a tab under a
configured project. It sends via the project only after exactly one match is
found and the binding is saved. A project tab without the exact session ID
does not qualify.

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

Use this command to save a binding ahead of delivery or to check why a
callback reports `cloud_session_not_found` for a project. Discovery only lists
tabs. It saves a binding when exactly one configured project matches,
and exits with an error if no project matches, several match, or the binding
cannot be saved. It does not call the Claude CLI, claim a tab, or send a message.

The binding is stored at `<tab_state_file>.routes.json`. When `tab_state_file`
is omitted, this is `<browser-config>.tabs.json.routes.json`. After discovery
succeeds, the original browser tab can be closed. Callbacks use a separate
inactive tab for delivery. If the route's browser ID or URL prefix changes,
run discovery again. The separate binding file keeps the tab-state format
readable by older Herder versions.

Exact session-id route keys do not need discovery. Legacy `"*"` entries are
ignored with a one-time warning; they never receive callbacks.


<!-- /coderabbit-ai-generated:v1 -->