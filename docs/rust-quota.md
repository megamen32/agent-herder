# Model interface quota

Quota describes the ability of the session's configured model interface to accept more calls. A plan can report a usage percentage without reporting its capacity in calls. Backend IDs in router snapshots are stable hashes of the local IDs.

| Adapter | Read source | Evidence available |
| --- | --- | --- |
| OpenAI / direct Codex | Codex subscription usage endpoint, using the configured local account | Primary and secondary usage windows, reset times, allowance and explicit limit flags |
| GLM | Z.AI Coding Plan usage endpoint | Reported plan windows, usage and resets |
| MiniMax | Token Plan remains endpoint | Reported plan windows, usage and resets |
| OCX / OpenCodex | `$OPENCODEX_HOME/codex-quota-cache.json`, defaulting to `~/.opencodex` | Per-account short, weekly and monthly percentages. The cache does not identify which accounts serve the selected model. |
| OmniRoute | `$OMNIROUTE_HOME/storage.sqlite`, defaulting to `~/.omniroute`, opened read-only | Exact named combos with concrete connection IDs or allowlists establish membership. Remaining percentages come from the latest snapshot for each member/window. |

Herder selects the adapter using the observed provider and configured endpoint. Unknown routes return a reason. OCX and OmniRoute snapshots have a five-minute freshness limit in interface observations. Each account appears once; the live OpenCodex pool includes its separate windows, while the interface observation retains the highest fresh usage percentage and associated reset time. Router APIs reuse their existing local management access; telemetry stores are read directly as a fallback.

OmniRoute's writer records a snapshot when a window changes. A stale row can therefore mean unchanged usage. Herder has no evidence to distinguish this from a stopped collector. An unrecognized combo strategy, dynamic target or unresolved membership leaves inventory unknown. For the OCX cache, a successful read is not a failed inventory: the accounts are shown in `interfaceQuota.backends`, and `model_membership: "unreported"` states that the cache does not say which accounts serve the selected model. `inventory_error` is reserved for a store that could not be read at all (missing, unreadable, too large). Neither source establishes a positive call-count sum.

For call counts, round-robin and combo routes sum reported capacity. Minimum and first-available policies preserve their own selection semantics. Unknown capacity in a pool produces an explicit partial observation when another backend has a known value. Percentages, time windows and token balances cannot be added as calls.

Router source references are OpenCodex's `src/codex/quota.ts` and `quota-types.ts`, and OmniRoute's `src/lib/db/quotaSnapshots.ts`, `src/lib/db/core.ts` and `src/lib/combos/steps.ts`.

## MCP reads and admission

`discover {"action":"model_quotas"}` returns the launcher's direct GLM Coding Plan, MiniMax Token Plan and Codex subscription observations. Each provider reports its own state, windows, usage percentage, reset time (Unix seconds), limit flag and allowance when available. Missing measurements are null. The Codex headline percentage uses the primary window. Its weekly window remains separately available. The three readers run in parallel, each under a four-second budget: a slow or unreachable provider answers with its own named reason (`timeout`, `provider_unreachable`, `credential_unavailable`) instead of stalling the others. One reading is reused for ten seconds.

A sibling `opencodex` object carries the OpenCodex account-pool facts. Herder first reads the local OpenCodex management API using its existing local management credential; it falls back to the local snapshot when that API is unavailable. A stale account is marked `stale` and its age is reported; stale values must not be used as current capacity. The store reports usage per ChatGPT account, never per model, so `model_windows` is `unavailable`. In client mode OpenCodex forwards management reads to its hub; a missing hub relay credential can leave the local cache old even while the client is running.

For OpenRouter, Herder asks the existing local OmniRoute usage API about each connected account. When OmniRoute's existing management API exposes an unmasked provider key, Herder also asks OpenRouter for that account's credits and key cap without persisting the key. Ordinary keys may not be allowed to read account credits. OmniRoute's `credits.remaining` may represent either an account credit balance or an API-key spending cap, so Herder reports it as `available_usd` and leaves `balance_usd` null when the API does not distinguish the two. Dollar figures are not added to percentage windows.

OpenRouter pools larger than 64 connections are bounded and return `accounts_partial: true`; the OpenCodex live API returns `inventory_partial: true` for inventories larger than 128 or containing malformed accounts. If the live API is unavailable, the legacy cache fallback instead reports `inventory_too_large` when it contains more than 128 accounts.

`session {"action":"status","session_ref":"…"}` resolves an authorized session, reads its last turn and returns a normalized `interfaceQuota` with its backend breakdown. Native Codex uses the rollout's provider and last recorded model, then asks an independent app-server connection for the effective configuration in the thread's working directory. Native OpenCode uses the provider-qualified session model. Ambiguous or unrecognized providers yield an unknown interface. Direct plan percentages alone cannot establish a remaining number of model calls.

`watch {"action":"status"}` includes compact launcher plan observations in `quotas`, and the observed model interfaces in `interfaces`. A pin's `quotaRef` is its zero-based index into that array. Interface snapshots can be reused for ten seconds within the same owner process, profile, model and endpoint. A partial sum reports `known_remaining`, `partial: true` and the number of unknown backends. The total `remaining` stays null.

Failed turns include the raw provider `class` when available, HTTP status, a redacted first message line, and `cause`. Causes are `quota_exhausted`, `model_unavailable`, `provider_unreachable`, `auth`, and `other`. A terminal Codex `task_complete` containing an error is a failed turn. A model-specific HTTP 503 is a model outage regardless of the subscription percentage. A failure classification describes that turn. The interface's current routing hint derives separately from observed capacity.

Quota reads are read-only, bounded operations. A missing credential, timeout, unsupported router or adapter error produces an unknown observation. Create, deliver and health never call these display adapters. A confirmed exhausted route can suggest an alternate. A failed quota lookup cannot veto admission.

Recovery can switch from a confirmed exhausted route. When an owner-authorized route has no usage reading, recovery can attempt it. Substituting a different OmniRoute credential still requires an exact route, model and account binding. Human stops, identity checks and the owner's recovery opt-in remain mandatory.
