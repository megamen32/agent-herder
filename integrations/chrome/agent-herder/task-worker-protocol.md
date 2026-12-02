# Herder browser-chat task worker

The task worker is an isolated MV3 channel. It does not change the existing
`/browser-extension` provider RPC used by `background.js`.

## Connection

The extension opens the configured WebSocket endpoint and sends:

```json
{"type":"task_worker_hello","version":1,"token":"<base64url>","worker":"agent-herder-browser-chat"}
```

Herder sends one task at a time:

```json
{"type":"task","version":1,"taskId":"opaque-id","provider":"chatgpt","operation":"send","args":{"chatId":"...","text":"..."}}
```

The worker executes the task through `browser-chat-kit` and posts exactly one
result for each accepted `taskId`:

```json
{"type":"task_result","version":1,"taskId":"opaque-id","ok":true,"result":{}}
```

Failures use `ok:false` and an object with stable `code` and human-readable
`message` fields. The server must treat `taskId` as an idempotency key and
reconcile a lost acknowledgement before assigning the task again.

## Expected browser-chat-kit API

The vendored module must export:

```js
export async function createBrowserChatKit(provider);
const kit = await createBrowserChatKit("chatgpt");
const result = await kit.run({ taskId, provider, operation, args });
```

`createBrowserChatKit` must resolve a provider-scoped client. `run` must be
bounded, use the signed-in tab owned by the extension, and resolve only after
the provider receipt or readback is available. It must reject with an Error
whose `code` is stable when the task cannot be admitted or its outcome is
unknown. The kit bundle must be self-contained for MV3 and must not read or
export cookies, tokens, or page credentials.

The current vendored file is an explicit unavailable shim because the shared
library is not present in this checkout. It makes the missing dependency
observable in the posted result and is the only file to replace when the
library becomes available.
