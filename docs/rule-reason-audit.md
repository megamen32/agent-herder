# First pass on rule reasons

Requested by `agent-herder/rules-carry-their-reason`, 31 December 2026.

| Retired wording in herder's AGENTS.md | Why it existed; evidence the loss is covered |
|---|---|
| `Always set due when putting work off` | Introduced while untracked deferrals could be lost (`3b285bfa19`). The owner superseded invented dates on 31 December. `docs/goal-tree.md#put-off-work` explains the separate dependency/condition fields and Herder's default date with readback for an undated `remind: true`. The rule retains `remind: true` and real dates; neither the board nor the reminder changes. |
| Separate `One failing harness never breaks another` bullet | `fd00d3b366` brought the requirement over from WISHES.md. `99ec9d21e5` independently documented the broader optional-harness invariant. Merged the two passages, retaining healthy adapters' lists and operations, reporting omissions, and core use with no adapter or just one. No adapter or error-path code changed. |
| Earlier standalone `Done means accepted live ...` bullet | `fd00d3b366` brought live proof over from WISHES.md. `aecc47909b` introduced the narrower independent-acceptance requirement but duplicated the whole delivery paragraph. The full older wording survives verbatim inside the stronger rule; the multi-step delivery procedure is unchanged. |

These are three obsolete instructions/passages, not a relaxation of the
owner's underlying guarantees. The other examples in the request are not
blanket permission to remove rollback behavior or change Dot scheduling.
