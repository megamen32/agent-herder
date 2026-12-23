# Delivering to claude.ai cloud sessions

`deliver_message` accepts an explicit claude.ai target as
`claude-web:<session_id>`, where the ID starts with `session_` or `cse_` and
the remaining characters are alphanumeric. The caller still needs the owner
instance's existing delivery authorization. Use `mode: "start"`;
attachments, settings and `expected_turn` are rejected.

To read such a session, register its ID once with `session_register`
(`instance_ref` of the `claude` owner) and call `session_messages`. Replies go
to `claude-web:<session_id>`, not to the registered `session:` reference.

Herder invokes Claude Code noninteractively with `claude -p --cloud`. Set
`HERDER_CLAUDE_WEB_CONFIG_DIRS` to a colon-separated list of authenticated
Claude configuration directories. They are tried in order when a session is
not present in the first profile, and the successful session-to-profile match
is cached in memory. Example:

```sh
HERDER_CLAUDE_WEB_CONFIG_DIRS=/srv/herder/claude-tg:/srv/herder/claude-default
```

`HERDER_CLAUDE_WEB_CONFIG_DIR` remains the single-profile fallback when the
plural setting is unset. An exact session entry in `HERDER_BROWSER_CHAT_CONFIG`,
or a project route with a previously discovered session binding, may provide a
browser fallback when the CLI reports `cloud_session_not_found` or
`cloud_sender_unreachable`. Legacy wildcard browser routes are ignored.
