# Which GPT account runs where

The owner's rule of 2026-12-29, OpenCode as of 2026-12-30:

| Harness | Account |
| --- | --- |
| OpenCode, OpenCodex (`ocx`) | both, the account is part of the model name; herder picks by the limits |
| Codex | `maha` only, signed in directly, without OpenCodex |
| ChatGPT Instant | `pro100` only |
| ChatGPT Dot | both |

The projects `video_watching`, `account-broker` (with the session host), `TelegramAuto` (with ATV
and TGC) and autogram never run on `maha`. The list is no code: it is `onlyAccounts`,
`exceptAccounts` and `accountPlaces` in herder's `worker-models.json`, see [overview](../../docs/overview.md). herder
itself refuses such a session at its creation and before every message, in every harness.

`account_guard.py` holds the same rule for a Codex started without herder. It is a
`UserPromptSubmit` hook and reads the same setting; a machine without herder needs a copy of
`worker-models.json` beside the script. It finds the project by the folder or by
the `origin` of the Git repository, so worktrees are covered too, and refuses the prompt with a
text that names the way out. If the hook itself fails, the prompt passes. It looks at the folder a session
was started in, not at folders a command later goes to.

Install: copy the folder to `~/.codex/hooks/account-guard`, add the command to `UserPromptSubmit`
in `~/.codex/hooks.json`, then trust it: Codex skips an untrusted hook. `hooks/list` of
`codex app-server` gives its `currentHash` for `[hooks.state."…"] trusted_hash` in `config.toml`.

Test: `python3 -m unittest discover -s deploy/codex-account-guard`
