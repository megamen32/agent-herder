# Indexed session reads

The existing transcript search owns one canonical SQLite corpus. Schema v5 stores
individual message rows in `session_search_messages`; Unicode61 and trigram FTS5
tables index those same rows. Global transcript search groups matches by session.
The two session tools query the same corpus and never fetch native history.
The established global-search refresh policy is preserved; only the new indexed
session reads promise zero provider-history calls.

## Workflow metadata search

The workflow built-in `herder("search_sessions", ...)` gives an owner search one
four-second admission/execution deadline. Native reads may block synchronously,
so this path runs them behind two owner workflow search slots, held until the
workers actually exit. Optional metadata/refresh work shares the same budget
and leaves one second for the existing authorized index and final access
checks. Available partial results keep their coverage and cursor. If nothing
verified is ready by the deadline, the workflow receives `owner_read_timeout`,
not an invented complete or empty result. Other workflow reads and ordinary
MCP admission retain their existing limits.

## MCP tools

`session_search` is retired: call `search_transcripts` with `session_ref` and the same arguments.

Both tools are flat names in the catalog and advertise `readOnlyHint: true`.

### session_search

```json
{"session_ref":"session:example","query":"refresh_access_token","limit":5,"around":1}
```

| Argument | Meaning |
| --- | --- |
| `session_ref` | Existing session reference, checked through the owner's normal authorization and binding path. |
| `query` | Literal text to find, including Russian, English, or code identifier substrings. |
| `limit` | Optional, defaults to 5; accepted range 1–20. |
| `around` | Optional, defaults to 1; accepted range 0–3 messages on each side. |

The result contains bounded message matches with `message_no`, `role`, `score`,
a highlighted `snippet`, and nearby message excerpts. Each excerpt is limited
to approximately 400 Unicode characters. `around: 0` omits neighbouring content.
Results match all query terms before ranking. `score` is the message's UTF-8
byte length; smaller messages come first, with deterministic ordering for ties.
Scores and ordering do not depend on other sessions' content. Bounded snippets
are extracted only for the selected page. There is no full-transcript return path.
The response also reports `coverage` (`complete` or
`partial`) and whether numbers describe the full normalized transcript or only
observed messages.

A store that is still on schema v4 returns `index_upgrade_required` (see the migration below).
A known session without indexed message rows returns `index_empty`; an unknown
or unavailable session returns `session_unavailable`. A valid query that has no
match in a nonempty index returns an empty match list.

### session_messages with last_assistant (formerly session_last_assistant)

```json
{"session_ref":"session:example","last_assistant":true}
```

Returns `{message_no, text, finished_at}` for the latest indexed, completed final
assistant answer. The content lookup is one SQL query using an ordered index;
authorization remains a separate required boundary. Commentary, reasoning,
intermediate assistant messages, running messages, and tool calls cannot qualify.

Finality comes from explicit native completion evidence, not from an assistant
role or the presence of text alone. `finished_at` is null when the provider proves
completion but supplies no finish timestamp. A missing completed answer is
reported explicitly rather than replaced with a progress message.

## Incremental observations

Existing transcript read/write observation paths populate the corpus while the
messages are already available. Stable native message identities make repeated
observations idempotent. Only new or changed message text updates the FTS tables;
changing completion or ordinal metadata does not rebuild unchanged text.

A bounded tail cannot establish absolute positions in unseen earlier history.
Such observations use stable observed message numbers and overlap anchors.
A subsequent complete snapshot may correct ordinal metadata while preserving
native identities and existing FTS postings. A disconnected new tail is appended
only when native completion timestamps prove that it follows the cached answers;
otherwise it remains partial until an anchored or complete observation arrives.
Partial coverage is not evidence
that the full transcript has been searched. Neither new tool contacts the
provider to fill gaps or obtain messages that have not yet been observed.

Normal Codex transcript reads may make one bounded completion-metadata observation
when a changed page lacks finality evidence. Repeated unchanged final pages reuse
cached proof. Native creation timestamps are retained separately from completion
times, for searches by time.

## What agents did at a given time

`search_transcripts` with `from` or `to` answers "who worked then, and on what":

```json
{"query":"webmin","from":"2026-12-13T09:09:00+03:00","to":"2026-12-13T18:46:00+03:00"}
```

| Argument | Meaning |
| --- | --- |
| `from`, `to` | A date (a whole UTC day) or a time. A time without a zone is UTC. |
| `query` | Words, phrases, `AND`, `OR`, `NOT` and parentheses, as without dates. A word is also found inside a longer one, `NEAR(…)` only asks for its words in one message, and `^` is ignored. Empty: every session that worked in the span, quoted by its first request and last answer. Tool input is searched too, tool output is not. |
| `harnesses`, `project` | Narrow the search; a harness that is not named is not asked. |
| `limit` | 1–200; 12 for a query, 50 for an empty one. |

OpenCode, ZCode and Codex keep their own history on this machine, and those hours are read from it
(`source: "harness_history"`). Nothing is indexed beforehand and nothing runs in the background.
A session herder never registered is found as well: its `session_ref` is null and `session_id` is the
native id. Only the owner of the instance gets such answers, and secrets are removed from quotes.
The store is used only if it holds sessions registered for the instance, so a harness on another
machine is not answered from this one.

Claude's sessions live on claude.ai. The account's list tells when each one began and was last active,
and only those that could have worked in the span are asked, only for its hours (`listHistory` of the
adapter), if the span is no longer than three days. What takes longer than the answer may wait goes on
being read: `limitations` says how many, and the same question half a minute later has them. Past hours
are kept in memory and not asked for twice.

ChatGPT, and a harness whose store is out of reach, answer from the messages herder has read
(`source: "herder_index"`). Their coverage is always `partial`; `unread_sessions` counts those of which
nothing is known. The pages of ChatGPT are never opened.

Results stand in the order the sessions began to work in the span. `continue_from` says where the list
was cut, `read_up_to` where reading stopped for lack of time.

## Existing search and migration

An explicit, fenced v4 → v5 migration preserves the existing cached searchable
documents as legacy rows. These rows remain available to global search but are
excluded from message search and last-assistant selection. A complete normalized
observation replaces the legacy row with message rows. Temporary legacy data is a
migration bridge inside the same corpus, not a second search service.

Fresh owner bootstrap provisions schema v5. An existing v4 owner can be upgraded
through the maintenance command built from this revision. Stop the running v4
owner before migrating, and start a v5-capable build only after migration succeeds:

```sh
cargo run --locked --manifest-path crates/herder/Cargo.toml \
  --bin herder_state_migrate -- \
  upgrade-search --trusted-owner-profile /absolute/path/to/owner-profile.json
```

The command verifies the authority generation, pinned database/gate identity,
and exact source schema. It consumes the old writer and verifies the new schema
before reporting success. The store's directory may be reached through a symlink.
A failure prints `error` (the step) and `detail` (its cause), and leaves the store
on its old schema. Repeating it on a validated v5 authority reports
`changed: false`. Opening or querying a store never implicitly migrates it.
Existing v3/v4 stores remain readable by their established paths until an explicit
upgrade; v5 message indexing requires the new schema.

Global search covers Codex, OpenCode, ZCode, ChatGPT and Claude sessions. It
refreshes a few transcripts of the local harnesses before answering; ChatGPT and
Claude chats are found only by the messages herder has already read, because a
search never opens their pages. `semantic: "not_indexed"` means that a harness
has no vectors, and its exact matches are the whole answer.

Global search retains session-oriented results and authorization before counting
or pagination. Ordinary multiword queries and explicit `AND`, `OR`, `NOT`, and
parenthesized expressions combine matching session sets. Terms may occur in
different messages of the same session; `NOT` excludes the entire matching
session. Exact phrases, proximity expressions, and start anchors are evaluated
within one message. Leaf expressions use bound SQL parameters, and parsing has
explicit length, token, and nesting limits.

## Validation

Regression coverage includes a synthetic 200-message Russian/English transcript,
identifier substrings that require trigrams, repeat observations, changed tails,
bounded Unicode snippets/context, completed-answer filtering, authorization,
empty/unavailable sessions, shared global search, and explicit migration fences.
