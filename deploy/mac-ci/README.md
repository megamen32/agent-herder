# Native Mac checks on owner machines

`macbook-m1-node` is the arm64 worker (`user`, one check at a time, two
Cargo jobs, `nice 15`). A native Intel Mac can use the same folder and
scripts with an `x64` setting. The 8 GB Mac Mini is not a build worker.

| Check | Where it runs |
| --- | --- |
| Ordinary same-repository arm64 PR | Native package check and load-watch tests (when selected): M1 if free and reachable, otherwise GitHub `macos-15` |
| Herder process supervision (`launchd` bootstrap) | GitHub, including when a personal Mac handles the rest of the leg |
| Ordinary same-repository x86_64 PR | GitHub `macos-15-intel` until a native Intel Mac is configured |
| Fork, archive (`full-ci` when it builds an archive), push, release, schedule, manual workflow | GitHub |

Rosetta already runs x86_64 executables on this M1 (`arch -x86_64 uname -m`
returned `x86_64`). Cross-compiling Rust would also require the x86_64 Rust
standard library, which is not installed for the pinned toolchain. Even
with it, `scripts/package_macos.py --check-only` requires host architecture
to match the target. Translated tests are not a replacement for the existing
native x86_64 leg. Nothing needs to be installed or changed for Rosetta.

## Trust boundary

Never register a laptop as a runner in the public repo. A fork can change
`runs-on` in its workflow; a job-start hook alone cannot prevent assignment.
The public workflow uses hosted labels only. The server-100 watcher is the
only caller of the SSH worker: it independently verifies the repository ID,
run event and linked PR, current same-repo head, current merge commit and
offer age before making an SSH request. The worker's start gate additionally
requires a fresh exact SHA, matching native target, idle lock and disk
headroom. Fork PRs do not get through either route.

No GitHub credentials or SSH agent are forwarded. The worker fetches public
source by SHA in a fresh, capped APFS work image, builds with an explicit
environment and a per-process macOS sandbox limiting reads from the owner
home and writes outside the workspace. The Mac is for trusted first-party
source, not for untrusted code or as a replacement for VM isolation. It uses
existing Xcode CLI tools, Node 22 and the pinned Rust installation. No sudo,
GUI, sleep assertion, VPN or network setting change. The 12 GiB work image
requires at least 32 GiB free before starting; the worker drops the image
after completion or before the next start. If the image fills, it falls back.
The worker runs the native package check and selected load-watch tests using
the same script as GitHub; the existing portable Linux CI remains separate.
The process-supervision suite bootstraps jobs through the user's launchd.
On the M1, launchd refused admission in
[run 53051603523](https://github.com/megamen32/agent-herder/actions/runs/53051603523).
Rather than change the laptop's launchd environment or start jobs outside the
build sandbox, keep that suite on GitHub against the same merge SHA. If the
Mac is unavailable, the ordinary hosted job runs the entire leg.

## Install / disable

1. On the Mac, copy `install.sh`, `worker.py`, `provenance.py`, and
   `uninstall.sh` into a staging directory under `~/.herder-mac-ci` and run
   `bash install.sh macbook-m1-node arm64 2 "$HOME/.local/bin"` there. Remove
   the staging copies. This stages the worker and settings only.
2. On server-100, verify the existing host-key-pinned SSH route, without a
   terminal or agent forwarding:
   `python3 deploy/mac-ci/watch.py --probe macm1 macbook-m1-node aarch64-apple-darwin`.
3. Install `watch.py` and `provenance.py` in `~/.local/lib/mac-ci/` and `mac-ci-watch.{service,timer}`
   in `~/.config/systemd/user/`. Create `~/.config/mac-ci/broker.env` (0600)
   with `MAC_ARM64_SSH=macm1`, `MAC_ARM64_NAME=macbook-m1-node`. Leave
   `MAC_X64_SSH` / `MAC_X64_NAME` unset until a native Intel Mac is ready.
   The server needs Actions/PR read and Variables/Commit statuses write
   for the public repo; provide `GH_TOKEN_PUBLIC` on server-100 only or use
   its existing `gh` login. Reload user units, then
   `systemctl --user enable --now mac-ci-watch.timer`. Do not enable both
   the legacy Intel route and the new Intel route for the same machine.
4. To pause, run `bash ~/.herder-mac-ci/uninstall.sh` while idle: it disables
   starts and cleans up the workspace; an in-flight job holds the work lock.
   If it was busy, run uninstall again when idle. Scripts and the disable
   marker stay in the folder for inspection and explicit removal. To resume,
   remove only `~/.herder-mac-ci/disabled` after checking the worker.
   To turn off brokerage entirely, disable the timer and delete
   `MAC_ARM64_SSH_RUNNER` and `MAC_X64_SSH_RUNNER` (if present) from the repo.

An unavailable or busy worker is not offered. A stale offer gives the
hosted waiter three minutes to hear from the watcher; during an active
check the watcher refreshes the status. A lost connection or expired
heartbeat falls back to GitHub. If npm drops the native Rolldown binding,
the worker retries the locked install once, then falls back if it still
cannot load Rolldown. A reported failure from the native check
does not rerun it on GitHub.

## Acceptance

1. Use a real same-repository PR affecting macOS without an archive request.
   Record the exact SHA, Mac name, public run URL and elapsed time from
   `journalctl --user -u mac-ci-watch.service`. Compare against queue and
   execution time separately for a similar GitHub run. When supervision is
   selected, record its hosted time separately and also record the elapsed
   time for the complete arm64 leg. Full hosted baseline:
   [run 52909303016](https://github.com/megamen32/agent-herder/actions/runs/52909303016),
   51m49s arm64 execution.
2. Pause the idle M1 and check that the next eligible PR runs on `macos-15`.
   Resume after readback.
3. For an eligible fork PR, confirm its hosted job ran and there was no
   matching dispatch in the watcher journal. Never register the laptop to
   try this check.

### Standing integration (arm64 only)

The dispatcher records each joined PR's exact head, repository ID, merge
commit and tree in the manifest, then publishes an owner-authenticated status
on the exact final commit. The broker and installed Mac worker separately read
the live GitHub run, refs, open PRs, commit chain and status creator. The Mac\nalso replays each merge tree from the public Git objects before checkout;\nmissing ancestry, conflict or an older Git falls back. A receipt
with a different owner, moved ref/head, missing or different merge/tree, fork,
non-integration push, or API failure falls back to hosted. A ledger change in
the final manifest commit is not attested. The Mac uses only the public API,
without credentials; rate limits also fall back. The owner account issuing the
receipt is trusted in the same way as the existing first-party PR admission;
a commit message or arbitrary branch push alone is never evidence. No archive
or release checks are admitted. Existing installations must update both the
broker and worker scripts together before the new lane can be used.
