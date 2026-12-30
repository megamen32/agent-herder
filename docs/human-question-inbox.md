# Central human questions and phone notifications

## Shared owner inbox

When the `claude-web` instance is registered, the owner inbox reads session and joined project thread lists with the existing Claude logins. It reads the latest 100 events only for waiting or changed sessions. The first idle listing establishes a baseline. A 429 pauses that account across inbox reads. `AskUserQuestion` closes on its matching tool result or control response. A `request_decision` result can just acknowledge publication: the thread's `open_decisions` determines whether to show the card.

These cards are `read_only`; `url` opens the Claude session or exact project thread. The list/events login has no verified, authorized route for returning a live `control_response` with `updatedInput.answers` or submitting a decision. No reply is sent as ordinary chat text. The owner integration check should compare a real pending prompt and a real open decision with the fixtures in `web/question_tests.rs`; the nonempty decision index and live permission envelope remain assumptions.

`GET /api/human-questions` returns `questions`, `partial` and `failed_sources`. A card has an opaque `id`, `source`, `title`, optional `session` and `asked_at`, `read_only`, and `fields`. Fields carry `id`, `question`, optional `description`, `options` (label and optional description), `multi` and `allow_free_text`. Protected prompts stay read-only. Legacy status, kind and workflow identifiers remain available.

The Questions page posts `{"id":"…","answers":{"q0":["Blue"]}}` to `/api/human-questions/reply`. Use **labels**, including for single choices. Internal consumers such as Telegram use `panel::human_questions::answer(&panel, id, answers)` after authenticating the owner. It rereads the source, resolves the current target server-side and returns `answered`, `already_closed` or `unconfirmed`. Do not retry an unconfirmed answer automatically. The old source-specific routes remain available for older clients.

Each connected native OpenCode reader pages recent sessions and reads `/api/form?location[directory]=…` once per distinct folder active in the last 14 days, with eight concurrent reads per instance. This avoids a permanent stream, reconnect state and a startup scan per listener when the inbox has no readers. It trades additional requests during polling for no idle connection. The form ID and session are matched against workflow questions by a digest. Only question forms are accepted. Labels map back to native option values, with arrays for `multiselect`; conditional fields use `when` rules. A reply goes to the exact session/form endpoint. Only 204 confirms acceptance; 404/409 close the card.

`goal_list` without a topic supplies shared items. Their `answer` field becomes `goal_set` → `choice` with the original question text, so a stale window cannot answer a replacement question. The normal shared-item transaction records the note and wakes the asker.

The authenticated cabinet now has a Questions section, including a direct mobile menu link and `/?page=questions&question=<opaque-id>`. The list uses `GET /api/human-questions`; ordinary workflow questions that the backend marks writable use `POST /api/human-questions/answer` with exact run and question IDs. Native Codex structured forms use `POST /api/human-questions/codex-answer` with the exact question ID, host/harness/native session tuple and complete field-ID answer map. Only a response `{ok:true,status:"resolved"}` is confirmed; HTTP 202 `submitted_unconfirmed` never triggers a repeat submission. A Notice request without its original interactive answer capability remains read-only. Secret questions never display their text in this list, and a notification never contains the question, answer, session, provider or secret. No notification button grants permission or answers a question.

The page shows partial/unavailable separately from an empty confirmed queue. It refreshes while visible, and the originating session link binds the exact host, harness, native session ID through the existing cabinet route. Duplicate identities cannot be answered. Only an explicit user click can request browser permission or subscribe; no subscription is considered confirmed until the server acknowledges it. Installing a home-screen web app depends on the browser and OS: no iOS or background delivery claim is made before device acceptance.

## Web Push transport contract

The web client and service worker implement the standard browser Push API. They are intentionally disabled unless the authenticated server reports an active Web Push configuration:

* `GET /api/human-questions/push`: `{available: boolean, applicationServerKey?: string}` (unpadded base64url P-256 public key).
* `POST /api/human-questions/push/subscriptions`: exact browser subscription JSON, returns `{ok:true}` only after durable owner-scoped storage.
* `DELETE /api/human-questions/push/subscriptions`: `{endpoint}`, returns `{ok:true}` after deleting that owner's record. Browser then unsubscribes; subscription failures roll back newly created local subscriptions.

The native server sender is implemented using [web-push-native 0.6.0](https://docs.rs/crate/web-push-native/latest), a pure Rust RFC8030/8291/8292 implementation, and the existing reqwest client. All routes use the exact owner gate; the delegated read-only SSO viewer cannot obtain subscriptions or private question text. Push endpoints and keys are never returned in list responses or logged. Outbound requests only use known browser HTTPS push hosts, with no redirects or proxy and bounded timeouts. Per-owner device subscriptions and per-question delivery receipts are durable, with endpoint ownership, stale subscription removal, deduplication and retry backoff. The sender polls the same owner pending list only while there are subscriptions and sends only `{"id":"<opaque-id>"}`. Provider acceptance is not evidence that a phone displayed or read a notification.

## Enable on the hub

Web Push is off by default. A deployment owner must deliberately provide these two settings to the existing Herder HTTP process:

* `AGENT_HERDER_WEB_PUSH_DIR`: an existing absolute, canonical, owner-owned directory mode 0700, with no group/other-writable ancestor. Its `vapid.key` is owner-only (0600 or 0400), containing the unpadded base64url encoding of exactly 32 bytes of a valid P-256 VAPID private key generated using trusted standard tooling. Never paste the key into chat, commit it, put it into browser config, or regenerate it on each boot. The server derives the public key for subscription and creates the protected `subscriptions.sqlite` in the same directory.
* `AGENT_HERDER_WEB_PUSH_SUBJECT`: a real deployment-owner contact in `mailto:owner@example.org` form, not a credential.

Invalid or missing settings leave the capability disabled; no key generation, subscription or push send happens by default. Even with correct configuration, the server sends nothing until the owner explicitly enables notifications on that device from the authenticated Questions page. Rotate a key only with a deliberate subscriber migration; existing clients must opt in under the new public key. An already in-flight push may arrive during unsubscribe. Use HTTPS for normal mobile browser access and the existing cabinet authentication; do not expose an unauthenticated listener or create a new external account.

Browser permission, VAPID provisioning and actual device delivery are independent deployment acceptance steps. Offline Node tests cover secret suppression, exact workflow and Codex field answers, duplicate IDs, same-origin click, permission denied, subscription storage acknowledgement and cleanup. Rust sender tests cover endpoint/keys validation, owner binding, durable dedup and encrypted request construction without a network send. These source tests do not prove mobile background delivery; verify on the actual device after approved deployment.
