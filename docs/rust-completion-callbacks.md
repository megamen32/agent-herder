# Child turn completion callbacks

A caller can be a registered session in a protected owner profile. The parent address contains host, harness and native session ID. A Codex launcher can obtain its own ID from the inherited thread identity. The owner must authorize both sessions before a parent delivery. Create accepts `on_complete: "notify_parent"` (the default for an attributed session) or `"none"`. A root has no callback target.

A callback is a short Herder message containing the child ID, title, terminal state, classified failure cause when available and a bounded excerpt from the last assistant message. The delivery identity belongs to the child and turn. The child’s own terminal result remains readable if a parent is busy, offline or unable to accept a message.

## Web parents and MCP clients

The former TypeScript ChatGPT wake tools bound a verified registry session to a workflow. The caller could await a job and redeem its terminal result. [PR #662](https://github.com/megamen32/agent-herder/pull/662) removed `src/mcp/chatgpt-wake-tools.ts` and `src/browser-wake.ts`. ChatGPT's MCP initialization metadata does not supply a routable conversation ID. Browser delivery requires a configured adapter and an owned conversation. See [Native browser routes](browser-chat-adapters.md#native-browser-routes).

Anthropic documents a cloud follow-up command. Pipe the message into `claude -p --cloud <session-id> --output-format json` and check both `ok` and the returned `session_id`. This requires a Claude Code cloud session ID, an existing Anthropic account login for the CLI and the organization's `allow_remote_sessions` permission. A message ID such as `cmsg_...` does not identify a documented cloud target. The command’s documented response does not include a client-supplied deduplication key. An adapter would need receipt reconciliation before replaying an interrupted send. [Claude Code cloud follow-ups](https://code.claude.com/docs/en/claude-code-on-the-web#send-follow-ups-from-the-cli)

The local isolated CLI help exposed Remote Control for a local terminal session. A `claude-code-remote` send/list tool was unavailable in this environment. Real Claude web delivery remains unverified.

The compatibility connector exposes `compat_task` get/answer/cancel when the native peer advertises tasks. Reading a task retrieves the operation outcome. An idle claude.ai thread cannot be addressed by returning a task result from an earlier MCP request.

## Native delivery and restart

The stdio owner checks attributed children in a background worker. A managed parent must resolve uniquely to a visible full address on a binding for the same principal. The parent delivery checks the write grant and HumanStop. Codex reattachment checks native identity, provider, working directory and quiescent turn before using the normal delivery path. Other adapters must support automatic delivery. Native Codex reports a turn ID and result from its thread history. Other sources must expose a verifiable terminal turn. Idle alone never triggers a wake.

A fenced settings row holds the original message for each child and turn. Workers lease the row before sending and use a stable request key with the receiver's delivery ledger. An interrupted lease expires. Failed attempts back off up to one minute. A confirmed durable delivery receipt closes the row. The child’s completion is independently observable through its native history and watch status.

After five minutes without a confirmed callback, Herder queues one service-labelled warning to the same parent. `HERDER_CALLBACK_FAILURE_MINUTES` changes the threshold to a positive number of minutes. The warning uses the same durable delivery path; if that route is unavailable, it remains queued until the route recovers. Claude browser delivery still uses the owner's composer, so the visible prefix does not establish a separate sender identity.

For OpenCode, `session_messages` accepts the cursor `last_assistant` to read the latest assistant message. When a complete history snapshot is too large or changes while being collected, pagination falls back to native pages marked `consistency: "live"`; concurrent changes may affect subsequent pages. Oversized pages are returned in bounded text fragments with an offset and a last-fragment flag. Fragment cursors verify that the source page has not changed.

Run `tests/native/parent_callback_smoke.py` with absolute `--herder`, `--bootstrap`, `--codex` and `--artifacts` paths. The stand creates its own HOME, authority and Codex profile and serves a deterministic model on ephemeral loopback. Its JSON receipt links the parent’s native rollout.
