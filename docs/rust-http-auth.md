# Serve one BezHarness owner over HTTP

On Linux or macOS, build the Rust launcher and optionally the existing Vite panel from the repository root:

```sh
cargo build --locked --manifest-path crates/herder-http/Cargo.toml
npx --no-install vite build
crates/herder-http/target/debug/herder-http \
  --trusted-owner-profile /protected/owner.json \
  --web-root dist/web-static --listen 127.0.0.1:8787
```

Use the native launcher's provisioned, protected profile and store. The launcher opens the same owner, starts its normal automation driver, and shares its task server across requests. Give a shadow deployment a separate profile, gate, store and native adapter. The HTTP listener speaks plain HTTP. Default listen address is `127.0.0.1:8787`. Port zero selects a free port.

## Access modes

Pass `--auth-config /protected/http-auth.json`. The discriminant is `mode`. One external identity maps to the principal in the trusted profile. Clients cannot choose a principal or attach themselves to a session through MCP metadata. The owner's grant, HumanStop and receipt checks still apply.

* **none** (default): `{"mode":"none"}`. Local processes can act as the owner. A non-loopback bind requires `--insecure-no-auth`.
* **forward-auth**: `{"mode":"forward-auth","trusted_proxies":["127.0.0.1/32"],"header":"X-Forwarded-Email","identity":"owner@example.org"}`. An exact, single identity header from a configured TCP peer grants access. An absent header returns 401. An untrusted peer or a different identity returns 403. Forwarded address headers never establish trust. A loopback trust entry also trusts local processes that can connect directly. Isolate the backend from untrusted processes or put nginx in its own network namespace and restrict the listener to that namespace.
* **oidc**: use an external OpenID Provider that issues signed JWT access tokens for a dedicated API audience. Example file:

```json
{
  "mode": "oidc",
  "issuer": "https://idp.example.org",
  "audience": "https://herder.example.org/mcp",
  "resource": "https://herder.example.org/mcp",
  "subject": "stable-owner-subject",
  "email": "owner@example.org",
  "required_scope": "herder",
  "jwks_ttl_seconds": 300
}
```

The issuer and subject together identify the owner. Optional `email` adds an exact match and requires `email_verified: true`. Optional `required_scope` matches one word in the access token's scope. Keep the audience distinct from the browser client ID. The older TS connector issues opaque, hash-backed access tokens in `src/mcp/oauth-token-store.ts`. The TS fleet cabinet delegates cookie checks in `src/web/fleet-owner-auth.ts`. Configure a JWT-issuing IdP for the Rust bearer mode.

* **oauth**: when `--public-origin` is an HTTPS origin and no `--auth-config` is supplied, Rust automatically enables the built-in MCP authorization-code server for `${origin}/mcp`. It publishes RFC 8414 and RFC 9728 metadata, dynamic registration for HTTPS and loopback redirect URIs, PKCE S256 consent through the local owner SSO check, rotating opaque access and refresh tokens, and revoke. JavaScript and other non-HTTP redirect schemes are rejected. Registration requires JSON and token or consent requests require form encoding. Token values are never stored in state. State defaults to `$HOME/.agent-herder/oauth.json` and can be relocated with `AGENT_HERDER_OAUTH_STATE`.
  An explicit `--auth-config` (including `{"mode":"none"}`) keeps the built-in OAuth server off even for an HTTPS public origin.

The OAuth gate applies to the exact `/mcp` route. Its protected-resource metadata and OAuth endpoints remain discoverable, and the web cabinet keeps the behavior of mode none when the built-in OAuth mode was selected automatically. An explicit `--auth-config` continues to apply its configured gate to the application routes.

The local fallback for clients without OAuth support is a long-lived bearer token. Run the same launcher version as the service with `--public-origin` and `--issue-oauth-token /protected/mcp-token`, pointing it at the service's OAuth state path. The command uses the trusted owner profile, creates a one-year token, writes its bearer value followed by a newline with mode `0600`, and refuses to overwrite an existing file. It prints only the destination path. After it succeeds, the running service can accept the token without a restart; configure the client to use the file as `Authorization: Bearer` without the trailing newline.

The launcher and HTTP OAuth handlers serialize state updates using a private `.lock` sidecar next to the state file. Keep the state directory and sidecar on the same local filesystem for both processes; do not remove the sidecar while either process is running.

After the owner submits consent, the client callback receives an HTTP 303 redirect so the browser uses GET and does not forward the consent form. The redirect returns the original `state` and the same `iss` advertised by protected-resource discovery and authorization-server metadata. The metadata advertises RFC 9207 issuer identification. SSO and consent pages are intermediate browser steps; rejected requests stay on BezHarness and do not redirect to the client.

The authorization and consent handlers send the browser cookie to `http://127.0.0.1:18991/check`. They accept the SSO response only when it is HTTP 204 and its `X-GPTAdmin-User` value exactly matches the principal in the trusted owner profile. Missing cookies, a missing identity, and a different identity return HTTP 401.

`AGENT_HERDER_SSO_READER=<user>` names one more SSO user who may look at the web panel: `GET` and `HEAD` pass, everything else answers `owner_sso_required`, and OAuth consent stays with the owner. It exists so that agents can check the live page in a browser. This user can read every chat the panel shows. Unset by default.

Discovery loads the configured issuer's OpenID configuration and its advertised JWKS over HTTPS (literal loopback HTTP is supported for fixtures). Redirects are disabled. Verification requires an unambiguous signing key ID, RS256 or P-256 ES256, exact issuer, matching audience, expiry and subject. Clock leeway for expiry and optional not-before is five seconds. Key cache TTL defaults to 300 seconds (range 1–86400). A missing key triggers one refresh, rate-limited to one per two seconds. Expired keys cannot authorize requests after a failed refresh. Revocation through JWKS changes takes effect on refresh. Individual JWTs can remain usable until expiry.

The public RFC 9728 document is available at `/.well-known/oauth-protected-resource` and its resource-path form, normally `/.well-known/oauth-protected-resource/mcp`. A missing or invalid token gets HTTP 401 with a Bearer challenge pointing to that document. A valid token for a different owner or missing owner scope gets 403. All application routes and static assets use the selected access mode.

## nginx

Terminate TLS on nginx. Set `--public-origin https://herder.example.org` and preserve that host on the upstream. BezHarness checks the configured Host and any browser Origin. Keep access tokens and cookies out of access logs. Serve static files only from a dedicated trusted build output directory.

Forward-auth example inside the TLS server block. Configure the SSO subrequest URL and response header to match your IdP's actual contract. nginx overwrites the client-supplied identity. The SSO must return 2xx only for a verified session and return 401/403 on denial.

```nginx
location = /_sso {
    internal;
    proxy_pass https://auth.bezrabotnyi.com/verify;
    proxy_ssl_server_name on;
    proxy_ssl_verify on;
    proxy_ssl_trusted_certificate /etc/ssl/certs/ca-certificates.crt;
    proxy_pass_request_body off;
    proxy_set_header Content-Length "";
    proxy_set_header X-Original-URI $request_uri;
    proxy_set_header X-Forwarded-Email "";
    proxy_set_header Cookie $http_cookie;
}
location / {
    auth_request /_sso;
    auth_request_set $owner_email $upstream_http_x_auth_request_email;
    proxy_set_header X-Forwarded-Email $owner_email;
    proxy_set_header Host $http_host;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header Authorization "";
    proxy_set_header Cookie "";
    proxy_pass http://127.0.0.1:8787;
}
```

For OIDC, proxy the public metadata and protected paths through the same location:

```nginx
location / {
    proxy_set_header Host $http_host;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header Authorization $http_authorization;
    proxy_set_header Cookie "";
    proxy_pass http://127.0.0.1:8787;
}
```

See [Permanent MCP address](mcp-public-address.md) for installing an already provisioned HTTPS origin from the owner cabinet and the tunnel privacy boundaries.

## MCP and panel coverage

The baseline launcher provided only `/mcp` with an unavailable authority/application. The new `/mcp` uses the native sessionless MCP 2026-07-28 protocol, including discover, sessions, session, create, deliver, resume, stop and task readback. Resume enqueues one continuation with its request key and preserves HumanStop. Client protocol translation is a separate component.

The Vite client uses `fetch`, a shared JSON helper and `EventSource`. Its session list and composer use these routes (relative to `/api`):

| Route | Rust response |
|---|---|
| GET sessions | Registered native IDs, harness, host, title and observed status in `{sessions,total,complete}`. Status and harness filters apply before limit. |
| GET sessions/:h/:id/details | `{session,messages,history}` from a registered target, bounded by limit. |
| POST sessions/:h/:id/message | Text, humanRequested, inputId and queue/steer mode map to an exact durable delivery. Returns admitted only on confirmed receipt. |
| GET sessions/:h/:id/message-status | Projects the stored delivery for the same session and inputId. |
| GET / and assets | Vite output when --web-root is supplied. |

### Remaining panel routes

Inventory from `src/web-ui/main.tsx`, panel components, settings clients and `fleet/client.ts`. Below, braces enumerate sibling paths, `:s` means `sessions/:harness/:id`, and all paths are under `/api`. No direct WebSocket constructor was found. S = one projection, M = a subsystem plus a tested wire contract, L = cross-system state, streaming or durable mutations.

| Size | Calls and dependency |
|---|---|
| M | POST sessions (UI creates an empty named session with cwd/model/tier), :s/{stop,resume,model,inspect,visualization,transcript}, sessions/{label,active}, session-target. The create dialog differs from MCP create-with-prompt. |
| M | :s/permissions[/:requestId], :s/convert, sessions/codex/:id/service-tier, sessions/zcode/:id/queue-processing, sessions/chatgpt/rescan. Queue edits, provider controls and permission receipts need native support. |
| L | events/stream (SSE), transcript cursors and older history; session-images[/:id], session-files[/:id], composer/transcription. |
| L | fleet/{hosts,inventory,sessions,session,control,create}, session-target remote routing, jobs[/:id[/cancel]], scheduled-tasks[/:kind/:id]. |
| M | adapters, models, model-launch-verdict, fs/dirs, harness-runtime, statistics/activity, logs, resources/s21-lease, state-separation. |
| L | autopilot/{overview,policy,sessions/:h/:id,sessions/:h/:id/choice-status}, automation/launch-policy, session-autostart[/{harnesses/:h,sessions/:h/:id}]. |
| M | quota-lens/{codex,status,keys,rows,summary,fastagent}, codex-quota-guard, hooks, hooks/prohibitions. |
| L | settings (including audit, rollback, common/{opt-in,sync,restore}, background-indexing, connections/{check,revoke}, fleet-confirmation and automation/{disarm,stop-current}), mcp-connection, rag/{index,search/stream,settings}. |
| M | Browser authorization-code login with PKCE, state, callback, protected session cookie and logout. Use local or forward-auth mode for the interactive panel today. |

The retired panel `GET /api/autopilot/choices` and `POST /api/autopilot/choices/select` routes are no longer served. This does not remove legacy choice holds or their state files. Modern choice waits continue through ordinary human input to the selected session.

The retired panel `GET /api/adapters/events`, `GET/PUT /api/autopilot/goals/{harness}/{id}` and `GET /api/sessions/activity/goals` unavailable handlers are no longer served. The dynamic adapter POST route, active session inventory, native `/goal` commands and MCP goal operations are unchanged.

## Isolated acceptance

`cargo test --locked --manifest-path crates/herder-http/Cargo.toml --test launcher` runs the executable with fresh protected state, curl, Python 3 and Python cryptography. The AHAP peer and JWT issuer are local test fixtures. To also exercise Chromium, set HX_HTTP_WEB_ROOT to the built web-static directory and HX_HTTP_SCREENSHOT to an output PNG path, and make Node's playwright and Chrome available. HX_HTTP_EVIDENCE selects an existing directory for sanitized curl transcripts.
