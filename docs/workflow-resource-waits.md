# Workflow resource waits: source contract

This is fixture/source support only, not a deployed or jointly integrated subscription engine.
`wait({ kind: "mcpResource", target, uri })`, `resource.wait(target, uri)` and
`bezbrowser.waitInbox(target, browserId)` return a disabled-wait error on the owner runtime.
The real transport remains disconnected until the managed GPTAdmin route is verified (#210).
The workflow `bezbrowser-chat`, which answers the side panel of BezBrowser, therefore uses the long call
`browser_chat {"action":"wait"}` of BezBrowser instead.
An optional source declaration is `export const on = { resource: { target: "server", uri: "scheme://resource" } }`;
this records metadata only and does not dispatch runs.

The runtime contract is **subscribe → non-empty acknowledgement → initial read**.
Never read before subscribing. A stream notification is only a wakeup to reread the resource,
not the resource value. Polling fallback must be explicitly opted into, and only for unsupported versions.
The existing `bezbrowser.waitChat` polling behavior is distinct; this does not change it.

For BezBrowser 0.4.1, the resource is `bezbrowser://chat/inbox/<browserId>` and its
compact state contains `queueId`, `revision`, `pending`, and `requests`. `browser_chat`
poll and claim return metadata only. Fetch content with chunked `get` requests using
`maxBytes` at most 16384; retain a durable `replyId` for replies. Preserve `conversationId`;
`tabId` is not conversation identity. No exactly-once delivery, claim TTL, automatic child
cancellation, or tab lease is promised by this source contract.
