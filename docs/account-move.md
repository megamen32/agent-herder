# Move the sign-in of an account to another profile

An account has quota left, but the profiles that hold its sign-in are busy or
their machine is off: move the sign-in to a profile on another machine. The
[recipe](../crates/herder/workflows/account-move.ts) `account-move` does it with
the account transfer of BezBrowser (bezbrowser PR 35): the source profile
collects the cookies and the stored data of one site, the bridge queues them
encrypted for every trusted device, and the target profile applies the snapshot
once, all of it or none of it (it puts itself back when a cookie fails). The
bridge never sees plaintext.

## What must hold

- Both profiles are connected to **one** bridge: `browser_status` on it lists
  both. A profile on another machine takes part when its browser is connected to
  the same bridge; two bridges cannot exchange snapshots.
- The move writes the cookies and the stored data of that one origin only; the
  rest of the target profile stays as it is.
- The snapshot is a copy. The source keeps its sign-in; sign out there when a
  move, not a second place, is wanted.
- The origin opens in both profiles: the bridge reads its storage from a
  background tab and gives up after 15 s (`The origin tab did not finish loading
  within 15000 ms`; `https://example.com` does so on server-100). In a run that
  failure shows as `gptadmin_tool_failed`: ask `browser_account_save` by hand to
  read why.

## Run

On a workflow owner that reaches the bridge:

    workflow_run account-move {"from":"<browserId of the source>","to":"<browserId of the target>","origin":"https://chatgpt.com"}

Without `apply` nothing changes: the answer tells how many cookies and stored
entries a move would set and remove on the target, and how many the target has
already (conflicts). `browser_status` gives the ids; `origin` is exactly
`https://host`.

A real move changes which profile may enter the account: the owner decides it.
With their answer, the same call with `"apply":true`. The `state` of the answer:

| state | what it means |
| --- | --- |
| `applied` | the target applied the snapshot: the sign-in is there |
| `pending` | herder stopped before the bridge claimed the snapshot: nothing happened, run again |
| `claimed` | the bridge is still applying; read `browser_account_list` in a minute |
| `consumed` | the answer was lost; the audit of the bridge says the target applied |
| `apply_rolled_back` | the target could not apply everything and stands as it was; run again |
| `apply_failed` | the bridge lost the answer of the target: the sign-in may or may not be there. Open the origin on the target and look |
| `gone` | no audit to read (a bridge on another machine): open the origin on the target and look |

The apply is never sent twice: a call cut by a restart is read back from the
queue and the audit of the bridge.

## After a move

Herder enters an account through the browser chat instance bound to a profile
([browser-chat-parent-routing](browser-chat-parent-routing.md)). To use the
account at its new place, bind an instance to the target profile. The instance
of the old place keeps its conversations, on the sign-in that is still there.

## Live so far

On the owner's bridge (server-100, BezBrowser 0.8.15) the recipe ran once as a
dry run, on `https://bezrabotnyi.com` between the two profiles of that bridge:
both are paired devices now, and the run showed its numbers without writing
anything. A real move waits for the first one the owner asks for.
