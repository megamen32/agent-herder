# Working machine of a session (host / cwd targeting)

The work target advertises the machine and directory associated with a session.
Changing it leaves the native process and message delivery route in place.
**An `updated` receipt does not prove that the target machine is reachable or
that the directory exists.** Checking the directory on the destination before
declaring a cross-host target remains future work ([ROADMAP #761](../ROADMAP.md)).

## In the web interface

Expand **«Рабочая машина»** to see the machine label, host ID and working
directory. Choose a listed machine or enter a custom `hostId`. When switching
machines, enter the directory on the destination explicitly: leaving the field
blank reuses the current path. The session's project folder («Папка») is separate.

The panel starts with session data and reads the target from the server. After
submission it replaces the displayed target only on `updated`. It can display
`unreachable`, but the HTTP handler below does not generate that state. A failed
request can produce an error instead of a receipt.

## Panel HTTP API

Both requests require a nonblank `sessionId` and `harness`. The panel resolves
the session owner and finds the matching `session_ref` in the owner's `session_list`.
An absent match returns HTTP 409 (`unverified session`).

```http
GET /api/session-target?sessionId=example-session&harness=codex
```

GET returns `unchanged` with the current values repeated in `previous`. The
host comes from `workspace.node_ref`, then the row's `hostId`, then the owner
host. The directory comes from `workspace.path`, then the row's `cwd`, then
an empty string. Each field falls back independently.

```http
POST /api/session-target
Content-Type: application/json

{"sessionId":"example-session","harness":"codex","hostId":"worker-a","cwd":"/srv/project"}
```

POST trims the fields and requires at least one nonblank `hostId` or `cwd`.
An omitted or blank field keeps its current value. Use the destination's host
ID; the panel comparison ignores ASCII case and does not resolve loopback aliases.

The receipt contains `sessionId`, `harness`, `hostId`, `cwd`, `previous`
(`hostId` and `cwd`), `state` and an optional `reason`. POST checks in this order:

1. `unchanged`: the hosts match and the paths are identical.
2. `unsupported`: the resulting path is empty (`workspace_path_required`).
   The top-level fields describe the attempted target; `previous` is still current.
3. Otherwise the panel calls `session_set_workspace` on the owner. On success
   it returns `updated` using the returned workspace fields, falling back to the
   requested values for missing fields. This is not a second read of the session.

## Direct MCP call

Use the owner's `session_ref` from `session_list`. The flat tool
`session_set_workspace` maps to the `session` action `workspace`. Example arguments:

```json
{
  "session_ref": "<session_ref from session_list>",
  "workspace": {"node_ref": "worker-a", "path": "/srv/project"},
  "request_key": "example-workspace-change-1"
}
```

The owner checks session write permission. The result contains `session_ref`,
`workspace`, `workspace_revision`, `updated_at` and `workspace_source`
(`session_declaration`). The panel constructs its own `state` and `previous`.
To clear the declaration through MCP, pass `workspace: null` with a new request
key. Blank panel fields do not clear it.

## Fleet control

The separate fleet `set-target` operation reads `session_context`, requires
an absolute path and a host in the fleet, and returns `unchanged` for an exact
match. For a change it calls `session_set_workspace` and checks the returned
host and path. On a call error it reads the context again to check the outcome.
That check confirms the advertised values only.
