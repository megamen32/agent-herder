# Central human questions and web notifications

The authenticated cabinet has a Questions section at `/?page=questions&question=<opaque-id>`. On a computer, a normal browser click enables notifications. On iPhone, install the site from Share → Add to Home Screen, then open the installed app before enabling. A notification tap focuses the existing Questions tab and selects the question without navigating away from unsent form text; otherwise it opens the exact question URL. If the question is no longer pending, the page says it is already answered and retains the rest of the inbox.

The page shows partial/unavailable separately from an empty confirmed queue. It refreshes while visible, and the originating session link binds the exact host, harness and native session ID through the existing cabinet route. Duplicate identities cannot be answered. Only an explicit user click can request browser permission or subscribe; no subscription is considered confirmed until the server acknowledges it.

## Web Push transport contract

The web client and service worker implement the standard browser Push API. They are intentionally disabled unless the authenticated server reports an active Web Push configuration:

* `GET /api/human-questions/push`: availability, unpadded base64url P-256 public key and named devices with opaque IDs. Each device can be disabled by sending its ID as the DELETE endpoint.
* `POST /api/human-questions/push/subscriptions`: browser subscription JSON plus optional browser/platform `name`, returns `{ok:true,id}` after durable owner-scoped storage.
* `POST /api/human-questions/push/trial`: the current subscription's `{endpoint}`. Only the signed-in owner can send to a registered device, once per ten seconds across devices. Click «Прислать пробное уведомление» to test delivery. Single-field Codex and workflow actions appear only if all choices fit `Notification.maxActions`; Safari opens Questions.
* `DELETE /api/human-questions/push/subscriptions`: `{endpoint}`, returns `{ok:true}` after deleting that owner's record. Browser then unsubscribes; subscription failures roll back newly created local subscriptions.

The native sender uses [web-push-native 0.6.0](https://docs.rs/crate/web-push-native/latest) (RFC8030/8291/8292). It sends encrypted Declarative Web Push JSON (`web_push: 8030`) with an exact same-origin question URL, 24-hour lifetime, high urgency and a stable per-question topic. When `details` is enabled (default), a non-secret question includes the session title, project, question and timestamp; secret questions and disabled details remain neutral. A workflow question with one or two choices can be answered by an explicit notification action through the existing owner-authenticated answer route. If the action cannot be confirmed, the worker opens the page instead. The service worker handles both declarative navigation and sleeping-worker delivery.

The routes use the exact owner gate; the delegated read-only SSO viewer cannot obtain subscriptions or private question text. Push endpoints and keys are never returned in list responses or logged. Outbound requests only use known browser HTTPS push hosts, with no redirects or proxy and bounded timeouts. Per-owner subscriptions and per-question delivery receipts are durable, with endpoint ownership, stale subscription removal, deduplication and retry backoff. Provider acceptance is not proof that a device displayed or read a notification.

## Enable on the hub

Set the directory on the Herder HTTP process and verify the deployment contact:

* `AGENT_HERDER_WEB_PUSH_DIR`: an existing absolute, canonical, owner-owned directory mode 0700, with no group/other-writable ancestor. At first start the server creates missing `vapid.key` once, owner-only, containing the unpadded base64url encoding of 32 P-256 private-key bytes. Existing files are never replaced. The server derives the public key and creates the protected `subscriptions.sqlite` beside the key. Share this directory and key with Notice Place; do not copy the key into Git or browser configuration.
* `AGENT_HERDER_WEB_PUSH_SUBJECT`: deployment-owner contact, defaults to `mailto:postmaster@bezrabotnyi.com`. Override for other deployments.
* `AGENT_HERDER_WEB_PUSH_DETAILS`: optional `0`, `false` or `off` hides session and question details; default is on. Secret questions remain neutral either way.

The HTTPS proxy should serve these exact static paths without redirecting anonymous requests: `/manifest.webmanifest`, `/questions-sw.js`, `/assets/herder-icon-180.png`, `/assets/herder-icon-192.png`, `/assets/herder-icon-512.png`, `/assets/herder-icon-maskable-512.png`. The manifest uses `crossorigin="use-credentials"`. Keep the cabinet and APIs protected. Carry the complete original path and query through login, including both `page=questions` and `question`, and restore that same-origin address after authentication. Do not rotate the key without migrating subscriptions.

Browser permission, VAPID provisioning and actual device delivery are independent deployment acceptance steps. Offline Node tests cover secret suppression, exact workflow and Codex field answers, duplicate IDs, same-origin click, permission denied, subscription storage acknowledgement and cleanup. Rust sender tests cover endpoint/keys validation, owner binding, durable dedup and encrypted request construction without a network send. These source tests do not prove mobile background delivery; verify on the actual device after approved deployment.
