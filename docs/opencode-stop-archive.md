# OpenCode: stopping and archiving a chat with background commands

An explicit Herder `session_stop` sets the usual human hold, interrupts native
execution without resuming pending inputs, and stops the chat's transient
background shells. `session_archive` does the same shell cleanup before setting
the native archive marker. Both use the native job list already used for worker
observations and the same quiet cancellation operation. A stop for a *specific
delivery* retains its exact-delivery guard; it does not cancel unrelated shells.

OpenCode 2.6.7 advertises `POST /api/experimental/job/{id}/cancel?quiet=true`.
The adapter cancels only the named session's jobs and reads the native list
back. It does not kill a PID directly, send a prompt, or cancel another chat's
jobs or a shell declared persistent. Quiet cancellation is opt-in from the
server's API description; Herder does not use a noisy cancel on an older API.

The `background_jobs` receipt says `stopped`, `still_running` (with a count),
`unconfirmed`, or `unsupported`. An archive marker can be confirmed while
cleanup is not. A job that already started publishing a result can still wake
the chat: OpenCode's quiet cancel does not retract an already-published result,
and an HTTP 204 by itself does not prove cleanup. This is not a permanent
input filter. A person can write in the stopped native chat, and unarchive
restores an archived chat. Automation still respects Herder's explicit hold.

## Boundary check

On Linux, build `herder-http` with the ordinary `cargo build --locked
--manifest-path crates/herder-http/Cargo.toml --bin herder-http`. Set `HERDER_BIN`
to that binary's absolute path, and `OPENCODE_BIN` to the real OpenCode server
binary (not the service-selecting launcher). Run from the repository root:

```sh
python3 -uB tests/native/launch.py --ro-bind "$PWD/crates/herder/src/store" -- \
  python3 -uB "$PWD/tests/native/opencode_session_stop_probe.py" \
  --opencode "$OPENCODE_BIN" --herder "$HERDER_BIN" \
  --schema-dir "$PWD/crates/herder/src/store"
```

The stand uses a private network namespace, a temporary owner profile and a
fake model. It starts one background shell per chat and waits for each assistant
to answer before doing anything. Natural exit and external SIGTERM must each
produce one further turn. Herder stop and archive must remove the command and
produce zero further turns for 60 seconds after exit. The stand also verifies
that a new human prompt works after stop and after unarchive.
