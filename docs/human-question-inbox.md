# Central human questions and web notifications

The authenticated cabinet has a Questions section at `/?page=questions&question=<opaque-id>`. On a computer, a normal browser click enables notifications. On iPhone, install the site from Share → Add to Home Screen, then open the installed app before enabling. A notification tap focuses the existing Questions tab and selects the question without navigating away from unsent form text; otherwise it opens the exact question URL. If the question is no longer pending, the page says it is already answered and retains the rest of the inbox.

## Shared owner inbox

`GET /api/human-questions` returns `questions`, `partial` and `failed_sources`. A card has an opaque `id`, `source`, `title`, optional `session` and `asked_at`, `read_only`, and `fields`. Fields carry `id`, `question`, optional `description`, `options` (label and optional description), `multi` and `allow_free_text`. Protected prompts stay read-only. Legacy status, kind and workflow identifiers remain available.

The Questions page posts `{"id":"…","answers":{"q0":["Blue"]}}` to `/api/human-questions/reply`. Use **labels**, including for single choices. Internal consumers such as Telegram use `panel::human_questions::answer(&panel, id, answers)` after authenticating the owner. It rereads the source, resolves the current target server-side and returns `answered`, `already_closed` or `unconfirmed`. Do not retry an unconfirmed answer automatically. This is the only answer route: the old `/answer`, `/codex-answer` and `/claude-answer` routes are gone.

Each connected native OpenCode reader pages recent sessions and reads `/api/form?location[directory]=…` once per distinct folder active in the last 14 days, with eight concurrent reads per instance. This avoids a permanent stream, reconnect state and a startup scan per listener when the inbox has no readers. It trades additional requests during polling for no idle connection. The form ID and session are matched against workflow questions by a digest. Only question forms are accepted. Labels map back to native option values, with arrays for `multiselect`; conditional fields use `when` rules. A reply goes to the exact session/form endpoint. Only 204 confirms acceptance; 404/409 close the card.

`goal_list` without a topic supplies shared items. Their `answer` field becomes `goal_set` → `choice` with the original question text, so a stale window cannot answer a replacement question. The normal shared-item transaction records the note and wakes the asker.

A question with one single-choice field and no conditions shows each option as a large button (at least 44 px, with its description); one tap sends it. Several fields, multiple choice and conditional fields keep the form with radio buttons, checkboxes and «Ответить». The question opened from a notification comes first. After an answer the page keeps «<title>: Ответ принят.» (or «Уже отвечено.») even though the card is gone. Secret questions never display their text in this list.

The page shows partial/unavailable separately from an empty confirmed queue. It refreshes while visible, and the originating session link binds the exact host, harness and native session ID through the existing cabinet route. Duplicate identities cannot be answered. Only an explicit user click can request browser permission or subscribe; no subscription is considered confirmed until the server acknowledges it.

## Web Push transport contract

The web client and service worker implement the standard browser Push API. They are intentionally disabled unless the authenticated server reports an active Web Push configuration:

* `GET /api/human-questions/push`: availability, unpadded base64url P-256 public key and named devices with opaque IDs. Each device can be disabled by sending its ID as the DELETE endpoint.
* `POST /api/human-questions/push/subscriptions`: browser subscription JSON plus optional browser/platform `name`, returns `{ok:true,id}` after durable owner-scoped storage.
* `POST /api/human-questions/push/trial`: the current subscription's `{endpoint}`. Only the signed-in owner can send to a registered device, once per ten seconds across devices. Click «Прислать пробное уведомление» to test delivery. Buttons appear only if all choices fit `Notification.maxActions`; Safari opens Questions.
* `DELETE /api/human-questions/push/subscriptions`: `{endpoint}`, returns `{ok:true}` after deleting that owner's record. Browser then unsubscribes; subscription failures roll back newly created local subscriptions.

The native sender uses [web-push-native 0.6.0](https://docs.rs/crate/web-push-native/latest) (RFC8030/8291/8292). It sends encrypted Declarative Web Push JSON (`web_push: 8030`) with an exact same-origin question URL, 24-hour lifetime, high urgency and a stable per-question topic. The message is built from the common card shape (`human_question_push/message.rs`). When `details` is enabled (default), a non-secret question carries the card `title` (cut to 120 characters) and the first field's `question` (cut to 300); secret questions and disabled details remain neutral. The declarative body carries no time; the payload has `asked_at`, which the service worker writes as local time («07:01», «28.12 07:01» if not today) and sets as the notification `timestamp`.

For any source, a writable non-secret card with one single-choice field without conditions gets up to eight buttons and `reply:{field,labels}`. A press posts `{id, answers:{field:[label]}}` to `/api/human-questions/reply`: `answered` shows «Ответ принят», `already_closed` shows «Уже отвечено», anything else (unconfirmed, sign-in, network) opens the exact question. The whole plaintext message stays under 3 KB: the buttons are dropped first if they would not fit.

A device only hears questions first seen after it subscribed: the sender records each question's first sighting (`question_push_seen`) and each device's subscription time (`question_push_since`). After a start, or after the last device left, the first complete snapshot is a baseline whose questions never ring, so a restart does not ring questions that were already waiting. They stay on the page.

The routes use the exact owner gate; the delegated read-only SSO viewer cannot obtain subscriptions or private question text. Push endpoints and keys are never returned in list responses or logged. Outbound requests only use known browser HTTPS push hosts, with no redirects or proxy and bounded timeouts. Per-owner subscriptions and per-question delivery receipts are durable, with endpoint ownership, stale subscription removal, deduplication and retry backoff. Provider acceptance is not proof that a device displayed or read a notification.

## Enable on the hub

Set the directory on the Herder HTTP process and verify the deployment contact:

* `AGENT_HERDER_WEB_PUSH_DIR`: an existing absolute, canonical, owner-owned directory mode 0700, with no group/other-writable ancestor. At first start the server creates missing `vapid.key` once, owner-only, containing the unpadded base64url encoding of 32 P-256 private-key bytes. Existing files are never replaced. The server derives the public key and creates the protected `subscriptions.sqlite` beside the key. Share this directory and key with Notice Place; do not copy the key into Git or browser configuration.
* `AGENT_HERDER_WEB_PUSH_SUBJECT`: deployment-owner contact, defaults to `mailto:postmaster@bezrabotnyi.com`. Override for other deployments.
* `AGENT_HERDER_WEB_PUSH_DETAILS`: optional `0`, `false` or `off` hides session and question details; default is on. Secret questions remain neutral either way.

The HTTPS proxy should serve these exact static paths without redirecting anonymous requests: `/manifest.webmanifest`, `/questions-sw.js`, `/assets/herder-icon-180.png`, `/assets/herder-icon-192.png`, `/assets/herder-icon-512.png`, `/assets/herder-icon-maskable-512.png`. The manifest uses `crossorigin="use-credentials"`. Keep the cabinet and APIs protected. Carry the complete original path and query through login, including both `page=questions` and `question`, and restore that same-origin address after authentication. Do not rotate the key without migrating subscriptions.

Browser permission, VAPID provisioning and actual device delivery are independent deployment acceptance steps. Offline Node tests cover secret suppression, one-tap replies through `/reply` (answered once, then «Уже отвечено»), local time, duplicate IDs, same-origin click, permission denied, subscription storage acknowledgement and cleanup. Rust sender tests decrypt the message for OpenCode, shared-item, workflow and Claude cards, check the 3 KB limit, the subscribed-after and restart rules, endpoint/keys validation, owner binding and durable dedup without a network send. `tests/question-browser.cjs` (Playwright, 390/1280/1440 px) presses one option and checks the result. These source tests do not prove mobile background delivery; verify on the actual device after approved deployment.

## Notice Place incidents on the same devices

The owner turns web push on once, here, and gets both herder's questions and Notice Place incidents. Notice Place has its own sender, so an alarm still arrives while herder or server-100 is down; both use the same VAPID key pair, because a browser subscription is bound to that key.

* `AGENT_HERDER_NOTICE_PLACE_URL`: Notice Place address, for example `http://127.0.0.1:8091`. Herder calls `<address>/v1/push/subscriptions`.
* `AGENT_HERDER_NOTICE_PLACE_TOKEN_FILE`: absolute path of a file holding Notice Place's `NOTIFY_PUSH_TOKEN`. It is read on every attempt, so a new token needs no restart.

Without both settings nothing is sent. With them, every new subscription goes on as `POST` with the body herder stores (`name`, `endpoint`, `expirationTime`, `keys.p256dh`, `keys.auth`), every removal (by the owner, or a 404/410 from the push service) as `DELETE {"endpoint"}`, with `Authorization: Bearer <token>`. At start all current devices are passed on again (Notice Place updates by endpoint), which also covers the setting appearing for the first time.

The queue lives in `subscriptions.sqlite` (table `question_push_relay`) and keeps one pending request per device: the newest wins, so an old `POST` never revives a removed device, and a restart loses nothing. Only a 2xx answer settles a request; anything else is retried after 1, 2, 4 … up to 600 seconds. The owner's tap never waits for Notice Place. Endpoints, keys and the token are never logged.

The service worker shows a push that brings its own text: `{"kind":"incident","id","title","body","severity","url","tag","state"}`. The same `tag` replaces the earlier notice; a tap opens `url` if it is an absolute `http` or `https` address, otherwise the herder start page. The `{"id"}` question form is unchanged, and an unknown `kind` still shows a plain notice, because a browser may withdraw the permission after a silent push. `crates/herder-http/tests/owner_push_relay.rs` runs real herder-http against a fake Notice Place that is down at first; `tests/human-question-service-worker.test.mjs` covers the incident form.
