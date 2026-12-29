# Which GPT account runs where

The owner's rule of 2026-12-29:

| Harness | Account |
| --- | --- |
| OpenCode, OpenCodex (`ocx`) | `pro100` only; `maha` is paused in OpenCodex, so a request for it is refused |
| Codex | `maha` only, signed in directly, without OpenCodex |
| ChatGPT Instant | `pro100` only |
| ChatGPT Dot | both |

The projects `video_watching`, `account-broker` (with the session host), `TelegramAuto` (with ATV
and TGC) and autogram run on `pro100` only. The list is no code: it is `onlyAccounts` and
`accountPlaces` in herder's `worker-models.json`, see [overview](../../docs/overview.md). herder
itself refuses such a session at its creation and before every message, in every harness.

`account_guard.py` holds the same rule for a Codex started without herder. It is a
`UserPromptSubmit` and `CommandExecution` hook pair and reads the same setting. Command events persist the effective folder per stable session/thread id in a 0600 state file; prompt events read that state so a later shell `cd` cannot escape the guard; a machine without herder needs a copy of
`worker-models.json` beside the script. It finds the project by the folder or by
the `origin` of the Git repository, so worktrees are covered too, and refuses the prompt with a
text that names the way out. If the hook itself fails, the prompt passes. It follows the effective folder of each stable session; if the event payload has no stable session/thread id, the guard fails open rather than sharing state.

Install: copy the folder to `~/.codex/hooks/account-guard`, add the same command to both `UserPromptSubmit` and `CommandExecution`
in `~/.codex/hooks.json`, then trust it: Codex skips an untrusted hook. `hooks/list` of
`codex app-server` gives its `currentHash` for `[hooks.state."…"] trusted_hash` in `config.toml`.

Test: `python3 -m unittest discover -s deploy/codex-account-guard`
