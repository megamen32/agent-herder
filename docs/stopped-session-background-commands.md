# OpenCode: background commands on stop and archive

The hand-out [watcher guard](hand-out-background-wake-baseline.md) prevents
launching a recognized, unneeded CI watcher. It does not own shell processes
or stop a command already in flight. For those, the native OpenCode adapter
uses OpenCode's own job inventory and quiet cancellation, not a second shell
runner, a prompt asking the model to cancel, or an OS signal from Herder.

For `session_stop`, the existing Herder hold and exact turn interrupt are
unchanged. For `session_archive`, the existing native archive write comes
first. Both use the same background cleanup if this OpenCode instance
advertises `quiet` on the job cancel endpoint. Cleanup selects only running
shell jobs with the exact native session ID, and checks the inventory again
after sending quiet cancels. An archive receipt confirms the archive flag,
not a session-wide execution barrier. The `background_commands` receipt
separately says `none_running_observed`, `still_running` (with count),
`unverified`, or `unsupported`. A temporary hold-only stop cannot verify jobs
either. Retrying the same stop request key returns the original background
receipt, or a warning if it was not recorded. It does not cancel jobs started
by a later human prompt; use a new key to request a new stop.

This cancels jobs OpenCode still owns. A quiet cancel does not recall a result
already being delivered, and the per-job API cannot atomically close new job
admissions. OpenCode [#77727](https://github.com/anomalyco/opencode/issues/77727)
and [#63650](https://github.com/anomalyco/opencode/issues/63650) describe that
gap. The clear-job receipt includes this limitation. In particular, HTTP 204
alone does not establish that the job was cancelled quietly. Herder does not issue a blanket late interrupt that could
hit a new human prompt. No native session seal is installed; a person can
prompt OpenCode again, and unarchiving still uses the normal archive path.

## Isolated boundary check

Run with a candidate `herder-http` binary, the actual installed OpenCode binary
rather than the service-selecting launcher, and no credentials or real model:

```sh
python3 -uB tests/native/launch.py \
  --ro-bind "$PWD/crates/herder/src/store" -- \
  python3 -uB "$PWD/tests/native/opencode_stopped_session_probe.py" \
  --opencode "$OPENCODE_BIN" --http "$HERDER_HTTP_BIN" \
  --schema-dir "$PWD/crates/herder/src/store"
```

The existing full CI job **Native Codex and OpenCode recovery with a fake model**
builds and runs this HTTP path in its isolated native lane, including the standing
integration batch. The pinned 2.6.7 binary is separate from the recovery fixture.
There is no separate own-PR runner for these scenarios. Use \`--core\` instead of
\`--http\` for the stdio boundary. Omitting both and \`--schema-dir\` exercises
only the native API, not Herder's integration.

In native API mode on server-100 with OpenCode v2.6.7, all four shell processes
were gone, the running-job lists were empty, and the fake model saw respectively
1 (untouched), 0 (archive + quiet cancel), 0 (quiet cancel), and 1 (externally
killed) extra requests after the original answer. The zero-wake cases were
observed for 60 seconds after job exit. Explicit prompts worked after quiet
cancel and unarchive.

After rollout, run the same four-case fixture on server-100 with the installed
\`herder-http\` and OpenCode binaries; the launcher keeps its test chats, credentials
and model separate from the shared service.
