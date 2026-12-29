# Central human questions and phone notifications

The authenticated cabinet now has a Questions section, including a direct mobile menu link and `/?page=questions&question=<opaque-id>`. The list uses `GET /api/human-questions`; only ordinary workflow questions that the backend marks writable use `POST /api/human-questions/answer` with exact run and question IDs. A Notice request without its original interactive answer capability remains read-only. Secret questions never display their text in this list, and a notification never contains the question, answer, session, provider or secret. No notification button grants permission or answers a question.

The page shows partial/unavailable separately from an empty confirmed queue. It refreshes while visible, and the originating session link binds the exact host, harness, native session ID through the existing cabinet route. Duplicate identities cannot be answered. Only an explicit user click can request browser permission or subscribe; no subscription is considered confirmed until the server acknowledges it. Installing a home-screen web app depends on the browser and OS: no iOS or background delivery claim is made before device acceptance.

## Web Push transport contract

The web client and service worker implement the standard browser Push API. They are intentionally disabled unless the authenticated server reports an active Web Push configuration:

* `GET /api/human-questions/push`: `{available: boolean, applicationServerKey?: string}` (unpadded base64url P-256 public key).
* `POST /api/human-questions/push/subscriptions`: exact browser subscription JSON, returns `{ok:true}` only after durable owner-scoped storage.
* `DELETE /api/human-questions/push/subscriptions`: `{endpoint}`, returns `{ok:true}` after deleting that owner's record. Browser then unsubscribes; subscription failures roll back newly created local subscriptions.

The server-side sender is not implemented by the browser code. Do not return `available:true` until the sender is operational. Use the existing exact owner gate for all three routes; the delegated read-only SSO viewer must not read subscriptions or question text. Do not store push endpoints or keys in public logs, caches or response feeds.

Planned Rust sender: the established [web-push 0.11.0 library](https://docs.rs/web-push/latest/web_push/) implements RFC8188 authenticated payload encryption and VAPID. Use its standard request builder and the existing bounded HTTP transport (or the library's supported client), with HTTPS provider endpoint allowlist, no redirects, short timeouts, expired subscription removal, and no arbitrary URL egress. A separately provided private VAPID key file remains outside this repository; no automatic production key creation. Store subscriptions scoped to the exact authenticated owner, using the existing protected state directory with private permissions; deduplicate endpoint and pending question ID per subscriber. The sender reads the same owner-scoped pending list, sends only `{"id":"<opaque-id>"}`, and records successful provider acceptance independently from whether a phone displayed or read a notification. Never trigger a send from a public or arbitrary client request.

The source-only environment on server-88 has Node 22 but no Cargo executable or existing web-push lock dependency; dependency resolution/build must occur in an authorized Rust build environment before adding sender support. No unverified lockfile or invented crypto implementation is included.

Browser notification permission, actual subscription, VAPID key setup and device delivery are independent opt-in/deployment acceptance steps. Offline synthetic tests cover secret suppression, exact workflow answer, duplicate IDs, same-origin notification click, permission denied, subscription storage acknowledgement and cleanup; they do not prove mobile background delivery.
