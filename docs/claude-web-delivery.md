# Delivering to claude.ai cloud sessions

## Open a successor chat (adapter only)

With web profiles configured, the Claude adapter advertises AHAP `createSession`.
Example parameters:

```json
{"options":{"name":"Continue work","cwd":"/","sourceSessionId":"session_ABC","prompt":"Continue the investigation."}}
```

`name` and `cwd` satisfy the common AHAP contract. The CLI chooses the title.
Only the profile that reads the source row runs the command. Configure
`HERDER_CLAUDE_WEB_FOLDERS` on the adapter as a JSON map from lowercase GitHub
repository to absolute checkout root, e.g. `{"team/app":"/srv/checkouts/app"}`.
Use dedicated checkouts with no concurrent writers. The source must have one
repository, matching `origin`, a clean tree and a branch whose remote tip equals
HEAD. The source model is required. No caller-supplied folder or model overrides it.

The delivery CLI runs once with `-p --cloud --output-format json --model MODEL`
and a marked task on stdin. This headless contract has only been tested with a
fixture. Allow time for the CLI deadline (45 seconds), API reads and a possible
30-second reconciliation interval. Success returns `id`, `hostId`, actual `model`
and `bound_device_uuid`. If readback fails, keep the ID and re-read before use:
null fields can mean missing information. A device-bound chat may reject delivery.

On an ambiguous receipt, only GET requests follow: scan the owner's sessions
since launch and inspect opening events for the unique first line. Two complete
misses return `error.data.outcome: not_created`, as do explicit refusals.
An unreadable scan returns `unknown`. Never retry an ambiguous creation.
This operation has no automatic caller yet.

`deliver_message` accepts an explicit claude.ai target as
`claude-web:<session_id>`, where the ID starts with `session_` or `cse_` and
the remaining characters are alphanumeric. The caller still needs the owner
instance's existing delivery authorization. Use `mode: "start"`;
attachments, settings and `expected_turn` are rejected.

A registered session is read with `session_messages`. A reply may go to
`claude-web:<session_id>` or to its registered `session:` reference.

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

## Channels, threads and Duet

The `claude-web` instance registers everything the connected accounts hold by
itself; `session_register` is only a fallback.

- A channel (a project or a Duet room) is the session `chan_…`. It outlives the
  sessions that answer in it: reads take the channel's timeline, and a message
  to `claude-web:chan_…` or to its `session_ref` goes to the session that
  answers there now.
- A thread is its own `session_…`. Without one, as in Duet, it is the message
  `cmsg_…` and the channel's session answers for it. The channel is its parent:
  `session_list parent=chan_…`.
- claude.ai lists projects but no Duet rooms. Rooms are found by their mentions
  in known channels and kept in `$HOME/claude-channels.json` of the runner. A
  room nobody mentions takes one `session_register` with its `chan_…`.
- The list is served from memory and renewed behind the answer, at most every
  90 seconds, so something new shows up in the next `session_list`. One failing
  account does not affect the others.

## Export by link

Call the existing MCP tool `session_export` with
`{"session_ref":"https://claude.ai/code/project/chan_…"}`.
The dispatcher also accepts `link` as an alias. The project page's selected `?thread=cmsg_…` is only UI
state. The export includes the coordinator and every thread section, including
resolved threads and branches found only on the timeline. For one thread use a URL ending in its `cmsg_…`. Session
links ending in `session_…` or `cse_…` and Duet links ending in `chan_…`
also work.

The claude-web runner uses GET with the connected profiles in order. It uses the
existing CLI renewal path and reopens the profile once on a 401. A repeated
401 means sign in again. A 402/403 means the plan or
access may prevent reading. A 429 waits and retries at the same cursor.
Repeat the same call on `claude_export_running` to collect the result. After
a restart the same call reuses pages saved privately per profile and link.
Temporary failures get three retries. If the result includes `resumable: true`,
repeat the link when the service or sign-in is available again.

On server-100, open `index.md` in the returned directory under
`/home/roomhacker/claude-export/YYYY-MM-DD-title/`. A repeat export adds a
suffix if needed. The index lists counts and unread items. Incomplete and
empty reads are errors. Markdown masks common secret patterns. Treat raw
JSON and temporary page files as sensitive, as they retain original text.
