# Delivering to claude.ai cloud sessions

## Open a successor chat with a routine

The Claude Web adapter advertises AHAP `createSession` and `createFromSession`
only with a matching routine in `HERDER_CLAUDE_WEB_ROUTINES`. Set this to a JSON
array. Each entry has `fire_url` (the official Anthropic routine fire URL),
`token_file` (absolute path to a private 0600 file), `config_dir` (absolute path
of the owning web profile), and `repositories` (an array of `owner/name` strings).
Keep the URL and token out of source control. The owner sets the model, environment,
repositories and saved prompt on the routine. Restart the adapter after provisioning.
Example parameters:

```json
{"options":{"name":"Continue work","cwd":"/","sourceSessionId":"session_ABC","prompt":"Continue the investigation."}}
```

Only routines belonging to the profile that reads the source are eligible. Prefer
the first covering all repositories, then the first covering the first repository.
The task and `missingRepositories` name any missing sources. No match or no sources
means no POST. The 65,536-character limit preserves the brief and every letter;
only the oldest part of the cut can be dropped. Oversized letters refuse creation.

The adapter sends one [routine fire](https://platform.claude.com/docs/en/api/claude-code/routines-fire)
with redirects and retries disabled. A successful session ID is sufficient even
when the session has no model or repositories yet. `cse_` becomes `session_`.
HTTP 400, 401, 403, 404 and 429 are definite refusals. The adapter bounds the
operation at 210 seconds; its caller allows at least 240 seconds for this RPC.

On an ambiguous receipt, only GET requests follow: scan the owner's sessions
since launch and inspect user events for the marker inside the routine payload. Two complete
misses return `error.data.outcome: not_created`, as do explicit refusals.
An unreadable scan returns `unknown`. Never retry an ambiguous creation.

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

The `claude-web` instance registers the chats and threads discovered in its
connected accounts; `session_register` is a fallback. Background registration
walks one inventory snapshot per sweep and skips stale entries without
delaying other chats until the next sweep.

- A channel (a project or a Duet room) is the session `chan_…`. It outlives the
  sessions that answer in it: reads take the channel's timeline, and a message
  to `claude-web:chan_…` or to its `session_ref` goes to the session that
  answers there now.
- A thread is its own `session_…`. Without one, as in Duet, it is the message
  `cmsg_…` and the channel's session answers for it. The channel is its parent:
  `session_list parent=chan_…`.
- claude.ai lists projects but no Duet rooms. Herder looks for room links in
  the connected account's native session list, known channel timelines and
  threads. It verifies each room in that same account and remembers it in the
  runner's `$HOME/claude-channels.json`. A room without a discoverable link
  still takes one `session_register` with its `chan_…`. A project thread also
  listed as a standalone session appears once, under its channel.
- The channel list is served from memory and renewed behind the answer, at most
  every 90 seconds, with at most one renewal per account in flight. The account
  catalog walks native chats, joined channels, project thread sections and Duet
  timelines through their last page. Individual transcripts keep their separate
  page budget. One failing account does not affect the others.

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
