# Rollout lease files

Each resource has one holder file and one FIFO queue in the authority account's
`~/.herder/leases/`. Set `HERDER_LEASE_DIR` to an absolute directory to override
it. Keep these files on the same filesystem used by the owner. Other machines
must use that authority for the same rollout. Each reply names both absolute
paths in `files`. The filename uses the resource name with UTF-8 bytes outside
`A–Z a–z 0–9 . _ -` encoded as uppercase `%HH`.

Agents have three MCP tools:

- `resource_acquire {resource_ref, holder, ttl}` takes a resource or a place in
  its queue. `holder` is your mailbox, native or Herder session ID, `ttl` is in
  seconds (default 300). Position 0 holds the lease, position 1 has one session
  ahead. Asking again returns the same position and queue ID and prolongs it: a
  lease until `ttl` from now, never shorter than it was; a place by a day.
- `resource_status {}` lists what agents share and who has each, until when, why
  and who waits. With `resource_ref` it shows that resource in full: holder,
  FIFO, ages and expiry times. It takes nothing.
- `resource_lease_release {resource_ref, holder}` ends the lease or leaves the
  queue. With `queue_id` only that one.

Exclusive claims (`resource_claim`, `resource_renew`, `resource_release`,
`resource_bind`, `resource_register`, `resource_update`, `resource_get`) belong
to release tooling and supervised processes. They answer by name and are not in
`tools/list`. A resource needs no registration to be taken: any name works.

When the turn of a waiting session comes, herder writes it a letter (see below).

## Waiting without polling

A queued caller gets `meanwhile`: switch to other work, herder writes when the
turn comes, wait only if nothing else is left. `wake` says whether herder can
write to that session. The holder may be a mailbox id, a herder session
reference, `harness:native id`, or a native id with `info.harness`; a session
seen on the connection is used too. If none is known, `wake.ask` tells how to
name it once.

The turn letter goes to the mailbox topic `resources` with the waiter in `to`,
so it takes the same road as every letter: into the running turn or as a new
one, repeated after a refusal (1, 5, 15, 30, 60 minutes), not lost by a restart.
An agent keeps its place for a day without asking again. When its turn comes,
the resource is kept for it for 15 minutes; `resource_acquire`
takes it, and its own `ttl` counts from then. If it does
not, the next one is told. Release tooling and rows appended by hand keep the
plain TTL.

The grant stays marked in the lease file until the letter is written. `grep`
the topic file for `wake` lines to see when each letter arrived.

## A hold that ends by itself

Whoever holds a resource because of something else says so in `until`:
`session:<ref>` (or `harness:native id`) until that session has rested for ten
minutes, `run:<id>` until that workflow run has ended, `item:<topic>/<id>`
until that item of the shared list is closed, by anyone. Herder looks every 30
seconds, lifts the hold when that has happened, writes it to the topic `agents`
and tells the next in the queue. The holder need not be awake. `ttl` ends the
hold in any case; with `until` it is 6 hours unless given. What herder cannot
read it does not take for ended. An `until` it does not understand is left out
with a `warning`; the lease stands.

So a ban in words ("no restarts until I confirm") is written as a hold:
`resource_acquire {"resource_ref":"herder-restart","holder":"<id>","until":"session:…","info":{"purpose":"…"}}`,
and whoever wants to restart acquires the same resource and gets the letter.

## Shared resources are advisory

`resource_acquire` says who uses a shared resource (`herder-restart`,
`bezbrowser-restart`, `chrome-maha`, `chrome-pro100`, a phone), until when
(`ttl`) and why (`info.purpose`). A new grant writes one letter to the mailbox
topic `agents`; asking again for the same lease writes nothing. A caller who
finds the resource taken is queued and gets `advice` with the holder, the time
and the reason. A letter
that could not be written is reported in `letter.unsent` and never costs the lease.

Nothing may refuse work because of this state. `rollout-rust-http.py` holds
`herder-restart` for the time of the rollout, its checks and an automatic
rollback (at most 15 minutes, freed earlier if the script dies). A taken,
unknown or broken resource prints a `WARNING` and the rollout continues; a plan
without `--apply` shows the holder in `occupied`.

The same request works from a shell while Herder is down:

```bash
echo '{"resource":"herder-restart","action":"acquire","session":"my-id","ttl":900,"now":'$(date +%s)',"id":"'$(uuidgen)'","announce":true,"info":{"purpose":"why"}}' | herder-http --named-lease
```

## Commands that mark themselves

`resource_command {command, host, folder, repo?, holder, ttl?}` is for a tool that runs commands for
agents (it answers by name and is not in `tools/list`). Before the start it takes what the command
changes, by a short table ([lease_command.rs](../crates/herder/src/application/lease_command.rs)):

| command | resource |
| --- | --- |
| `systemctl restart/stop/start …` | `service:<host>/<unit>` (`herder-restart` for herder itself) |
| `kubectl set image / rollout restart / scale …` | `k8s:<namespace>/<kind>/<name>` |
| `kubectl apply -f x.yaml` | `k8s:<namespace>/x.yaml` |
| `docker compose up/down …`, `docker restart …` | `compose:<host>/<project>`, `container:<host>/<name>` |
| `npm/cargo publish`, `gh release …` | `publish:<git remote>` |
| builds and tests | `folder:<host>:<folder>` |

So a restart is seen from every worktree and a build blocks no other one. The answer has `taken` (give
each back by `resource_lease_release` with its `queue_id` when the command ends; `ttl`, 900 s unless
given, ends it in any case) and `warnings` to show the agent. A command never waits in the queue, is
never refused, is written nowhere, and no letter goes out. An unknown command changes nothing shared;
who needs another name calls `resource_acquire`. `herder-rollout` takes `herder-restart` itself.

## Join directly while Herder is down

For the resource named `deploy`, `deploy.lease` contains zero or one JSON line,
and `deploy.queue` contains one JSON line per waiter in enqueue order.
`session_id`, `queue_id`, `ttl` and `enqueued_at` are required. Timestamps are
Unix seconds. The optional `heartbeat_at` extends expiry to
`heartbeat_at + ttl`. Promotion sets `granted_at` and restarts the TTL.
`attempts` and `retry_at` in the holder row track the grant notification.

Use the same queue ID for retries. On Linux, with Bash, jq and flock, set
`session_id` to your own session ID and run the following on the authority host.

```bash
umask 077
dir=${HERDER_LEASE_DIR:-"$HOME/.herder/leases"}
queue_id=${queue_id:-$(uuidgen)}
row=$(jq -cn --arg s "$session_id" --arg q "$queue_id" \
  '{session_id:$s,queue_id:$q,enqueued_at:(now|floor),ttl:900}') || exit 1
if mkdir -p "$dir" && (
  flock -w 1 9 && printf '%s\n' "$row" >> "$dir/deploy.queue"
) 9>>"$dir/deploy.lock"; then
  printf 'Queued %s in %s/deploy.queue\n' "$queue_id" "$dir"
else
  printf 'lease unavailable_proceeding (%s/deploy.lease, %s/deploy.queue)\n' "$dir" "$dir" >&2
fi
```

The lock file has a stable inode. Cooperating writers use it for both files.
Herder replaces each data file using a temporary file and rename. It publishes
a promoted holder before compacting the queue and recognizes a repeated queue
ID after restart. A malformed waiting row is reported and skipped. If the
holder file or directory cannot be used, the caller receives
`lease: "unavailable_proceeding"` with the paths.

The TS `project_release_lease` tool sends unsealed project requests to
`herder_resource_bridge --advisory-queue` over stdin. The resource name is the
canonical Git common directory. Set `HERDER_RESOURCE_BRIDGE_BIN` to the
release's bridge executable (or install it on PATH). The fleet launcher exports
the manifest path. Configure the same absolute `HERDER_LEASE_DIR` for the TS
service and Rust owner when their accounts have different home directories.

On first access the bridge imports the unexpired holder from the old ledger.
Subsequent requests use the holder and FIFO files, including after restart.
The old ledger retains proof metadata for existing rollout readers. The
compatibility client returns the file paths and logs an advisory result if
the bridge cannot start or answer.
