# Free limit resets

Providers sometimes give an account a free limit reset that expires on a date. With this feature on, herder spends each one shortly before it expires. It is off by default and never buys anything.

## Turning it on

In the runtime settings document (`harness-runtime-settings.json`, read again on every pass, no restart needed):

```json
{ "limitResets": { "enabled": true, "leadMinutes": 60, "notify": ["mailbox-id"] } }
```

`leadMinutes` (15 to 1440, default 60) is how long before the expiry a reset is spent. `notify` lists mailbox ids to wake with a letter in the `agents` topic.

`whenExhausted` is off by default. It lists the providers (`claude`, `codex`, `zai`; `true` means all) whose resets are also spent as soon as their limit is 99% used. A weekly limit that refills by itself within a day, or a five-hour one within an hour, is waited for, unless the reset expires before that. A five-hour limit is worth a full reset only on the reset's last day.

## What it does

- A pass runs every five minutes in `herder-http`. An account is read every six hours and once more right before a reset is spent. Off means no request at all.
- With `whenExhausted`, the usage of an account that holds a reset is looked up every ten minutes. For Claude this is one tiny turn of the CLI, because the usage API is throttled per account and running CLI sessions use that allowance up; it runs every two hours until the reset's last day. MiniMax and OmniRoute's ChatGPT accounts have no usage lookup yet and always spend by the clock.
- Several resets of one account are spent a day apart, so that each refills a used limit. With `whenExhausted`, the next one is spent as soon as the limit is used up again, an hour later at the earliest.
- An attempt is on disk before the request is sent. A lost answer is repeated under the same request id; only a clear refusal gets a new one. A refusal is retried every pass until the expiry.
- If the provider answers 429 to a reading near the deadline, the reset is spent from the last reading.
- Letters: a reset was found, spent, refused, lost, or an account or its usage cannot be read (for three hours and one hour). Each is sent once.
- `discover_model_quotas` shows `limit_resets`: the resets, when each expires and when it will be spent.
- The limit bars and the hand-out count with the next reset herder will spend: the thin mark reaches the end of the bar when that reset comes, before the provider's own date, and the caption names the day («сброс 6 января, сгорает»). A held reset that herder will not spend, because the feature is off or its sign-in is gone, leaves the provider's date, and the bar says so.

## Accounts

Existing sign-ins are used; herder never signs in anew.

| Provider | Sign-in |
| --- | --- |
| Claude | `HERDER_CLAUDE_WEB_CONFIG_DIRS`, `HERDER_CLAUDE_WEB_CONFIG_DIR`; `~/.claude` when neither names a folder; the CLI renews an expired token |
| ChatGPT (Codex) | Codex CLI, OpenCodex, OmniRoute connections through its local API |
| Z.AI | herder's own key or the OpenCode one, OmniRoute `glm` connections |
| MiniMax | MiniMax Code sign-in (`~/.minimax`), renewed by herder the way MiniMax Code does it, because the token lives twelve hours; the plan's API key cannot see the cards |

The journal is `~/.local/state/agent-herder/limit-resets/journal.json` (`AGENT_HERDER_LIMIT_RESETS_FILE`). It holds no tokens. If it cannot be read, nothing is spent.
