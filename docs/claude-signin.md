# Sign Claude in from the web page

Page «Лимиты», card «Вход в Claude». It lists every Claude profile folder herder
knows on this host (`HERDER_CLAUDE_WEB_CONFIG_DIRS` and `HERDER_CLAUDE_WEB_CONFIG_DIR`;
`$HOME/.claude` only when neither names one; the same list the limits use) and says for each: signed in until
a date, or needs a sign-in.

## How a sign-in runs

1. «Войти» starts Claude Code's own `claude auth login --claudeai` with
   `CLAUDE_CONFIG_DIR` set to exactly that profile folder (the CLI from
   `HERDER_CLAUDE_WEB_CLI`, default `claude`). herder does not do the OAuth
   exchange itself.
2. The page shows the link the CLI prints (only `https://` links on claude.ai,
   claude.com or anthropic.com with `oauth` in them) and a field for the code.
3. The code goes to the CLI's stdin once and is not kept by the page or by herder.
4. The result is read from the CLI and from the profile's credentials file:
   signed in, wrong code, time is up, the CLI closed, cancelled.

One sign-in per profile at a time. It ends by itself after 10 minutes, or 90
seconds after a code without an answer. A finished or cancelled attempt kills
the CLI. When herder stops, the CLI is killed with it (kill on drop, and on
Linux `PR_SET_PDEATHSIG`, so even `kill -9` of herder leaves no CLI behind).

## Who may start it

Only the owner's own page: routes are under `/api/settings/` inside the owner
cabinet (same-origin `Origin` check) and a change also needs the browser's
`Sec-Fetch-Site: same-origin` and no `x-opencode-session`. No MCP tool starts
it. A request names a profile by folder name, and only known folders are
accepted, so the CLI can never be pointed at another path. Nothing is logged:
the CLI output, the code and the credentials stay in memory; the output is
dropped when the attempt ends.

## What counts as «needs a sign-in»

The access token lives a few hours; the CLI renews it with the refresh token by
itself, so its expiry is not shown as a problem. A profile needs a sign-in only
when it has no refresh token (never signed in, or the CLI cleared it after the
server refused it) or its `refreshTokenExpiresAt` has passed. That date is set
at the sign-in, and Claude Code never moves it on a renewal (its credential
merge keeps the earlier of the old and the new date), so every sign-in has a
hard end; the card shows it and turns amber three days before.

## Why sign-ins were lost

Checked on server-100 on 29.12.2026 (dates only, no secrets read out):

- `~/.claude-web`: `refreshTokenExpiresAt` was 29.12 04:32 UTC. At 07:10 UTC
  the CLI tried to renew, the server answered «Refresh token expired», and the
  CLI cleared the tokens and wrote `loginEnded: "time_limit"` (Claude Code's
  dead-token clear, `tengu_oauth_refresh_token_cleared_on_disk`). That is the
  hard end of the sign-in, not a fault of herder.
- `~/.claude-web2`: cleared on 17.12 00:10 without `time_limit`, with its hard
  end still on 08.01. The server refused a refresh token that had not run out:
  most likely one already used by another copy (refresh tokens rotate).
  Unproven: nothing on disk names the other user.
- herder itself counted an expired access token as «login_expired» in the
  limits (`limit_resets::logins::claude_access`), after one renewal try through
  `claude mcp list`. So a profile nobody used looked signed out every few hours
  even with a good refresh token. Fixed: `claude_access` now asks the same
  `signin::decide::standing` as the card. A run-out access token with a good
  refresh token is `access_renewing` («вход есть, лимиты сейчас не известны»):
  the card shows it with the last known figures and their time, the owner gets
  no notice, and only a run-out or missing refresh token is `login_expired` /
  `login_required`. herder still never renews a token itself; Claude Code does
  at its next start.
