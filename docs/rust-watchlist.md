# Session watchlists

Call the MCP tool `watch` through a trusted owner profile. Each principal has independent named lists in the Herder state database. Omitting `list` selects `default`.

| Action | Arguments besides optional `list` | Result |
| --- | --- | --- |
| `pin` | `sessionId` or `target`, plus `goal` and optional `note` | Upserts a pin. Repeating it preserves the original pin and report timestamps. |
| `unpin` | `target` | Removes the pin if present. |
| `list` | | Returns full goals, notes, targets, `pinnedAt` and nullable `lastReportedAt`. |
| `status` | Optional `stalledMinutes` (1–525600, default 30) | Reads all pins and their latest authorized native observations in one call. |
| `mark_reported` | Optional array `targets` | Sets the report time for the selected pins, or for all pins when omitted. An unknown target rejects the entire selection. |

A target is an object with `hostId`, `harness` and `nativeSessionId`. Bare IDs must resolve uniquely. An explicit target can be pinned while offline. Configured peers use the connector's existing trusted stdio routes. An unreachable owner yields a row with state `owner_unreachable`; a reachable owner with no visible matching session yields `unknown`.

Status puts pins needing attention first, preserving insertion order within each group. The `attention` array indexes the returned pins starting at zero. A running session stalls once its last observed activity reaches the threshold. A completed, stopped or failed session is unreported until acknowledged, or when a subsequent observed finish is newer than its acknowledgment. Failures always need attention. Reading status does not acknowledge anything. Timestamps are Unix milliseconds and age is in seconds. Missing observations produce null times and counts.

Each list holds up to 12 pins. The compact JSON status payload is bounded at 16,384 UTF-8 bytes, a conservative upper bound for byte-based tokenizers. Status truncates escaped goal/note text to 96 bytes each and assistant text to 160, ending shortened text with an ellipsis. It reads the native transcript through the export digest parser without writing an archive.

Example request and its structured result for one offline pin:

```json
{"name":"watch","arguments":{"action":"status","list":"release"}}
```

```json
{
  "list":"release",
  "summary":"1 pinned; 0 need attention. owner_unreachable 1",
  "counts":{"owner_unreachable":1},
  "attention":[],
  "pins":[{
    "target":{"hostId":"build","harness":"codex","nativeSessionId":"s1"},
    "goal":"Verify release","note":"Coordinator thread",
    "state":"owner_unreachable","lastActivityAt":null,"ageSeconds":null,
    "stalled":false,"finishedUnreported":false,
    "lastResult":{"assistant":null,"task_complete":false,"counts":{"messages":null,"toolCalls":null,"errors":null}}
  }]
}
```

### Sessions created by the caller

A protected owner profile can bind `owner.caller_session` to a host, harness and native session ID. A local Codex launcher can instead inherit its UUID-shaped `CODEX_THREAD_ID`. Create records that identity automatically. Ordinary MCP client names and model-supplied message text cannot establish a caller session. Attribution is optional and grants no access.

Use `sessions {"action":"list","scope":"mine"}` for direct children, `tree` for descendants through creator or native parent-thread links, and `all` for authorized registered sessions. The default is `mine`. Without a caller identity, all three scopes return authorized rows. Scoped rows include the native ID, session reference, title, state, model, last activity and a bounded last-assistant snippet. Missing native metadata appears as null or unknown.

`watch list`, `status`, and `mark_reported` accept the same scope names. With a known caller these actions merge direct children with the list's explicit pins by default. Without one, omitting the scope preserves the named manual list. Acknowledging an implicit child does not add a permanent pin. Status shows at most 12 rows and reports the full selected count when truncated. Use list for the full selection.
