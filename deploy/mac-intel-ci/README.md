# The Mac checks on our own Intel Mac

Why: GitHub gives few macOS machines, and on 31.12.2026 the Intel checks of our pull requests waited for hours.
The owner, 31.12.2026: «а вот есть mac intel чтобы на нем собирать в чем проблема».

What goes to the Mac: the Intel leg of `macos checks` (`macos-15-intel`, x86_64-apple-darwin) of our own branches, of
main, tags, the night and manual runs. What stays with GitHub: the arm64 leg, since an arm64 binary does not run on
that Mac and `scripts/package_macos.py` refuses a non-native target; and every pull request of a fork. The Linux
rollout waits for neither leg.

## How strangers stay out

The repository is public, and a fork may name our runner in its own workflow file.

1. GitHub starts no workflow of an outside contributor before a maintainer approves it (repository setting under
   Actions → General; it stays on). The next two hold without it.
2. `macos.yml` sends a pull request to the Mac only when its head repository is this repository.
3. `guard-job.sh` runs before the first step of every job on the Mac, from the runner's environment, not from that
   file. It ends the job of a fork, of another repository or of another event before any step of it has run.

## Switch

The jobs read the repository variable `MAC_INTEL_RUNNER`: `["self-hosted","macOS","X64","mac-intel"]`. It is absent:
GitHub's machines, as before. Jobs that already wait need a new run.

`watch.py` on server-100 keeps the variable in step with the Mac (user timer `mac-intel-ci-watch.timer`, every two
minutes): it sets the variable while the runner `mac-intel` is online or busy and fewer than three Intel jobs wait
for it, and deletes it when the Mac is away or its queue is long. A run that has waited more than ten minutes for the
absent Mac is cancelled and started again once, so that it goes to GitHub too.

By hand: `gh variable delete MAC_INTEL_RUNNER --repo megamen32/agent-herder`, or `gh variable set
MAC_INTEL_RUNNER --repo megamen32/agent-herder --body '["self-hosted","macOS","X64","mac-intel"]'`.

## On the Mac: as the ordinary user, no sudo, one folder

    git clone --depth 1 https://github.com/megamen32/agent-herder   # or take the four scripts and two plists from deploy/mac-intel-ci
    bash agent-herder/deploy/mac-intel-ci/install.sh               # runner, Rust, the hook, launchd; prints what is missing
    TOKEN=$(gh api -X POST repos/megamen32/agent-herder/actions/runners/registration-token --jq .token)   # on server-100
    printf '%s\n' "$TOKEN" | bash ~/herder-ci/register.sh           # the token lives one hour and is used once

Everything lives in `~/herder-ci`: `runner/` (the runner with its `_work`), `cargo/` and `rustup/`, `logs/`,
`launchd/` (the two plists, linked from `~/Library/LaunchAgents`). launchd keeps `run.sh` running at nice 10 with
low-priority I/O; `CARGO_BUILD_JOBS=8` leaves half of the 16 threads to Chrome and BezBrowser. No window opens: the
jobs are children of launchd, not of Terminal. `clean-work.sh` (launchd, every six hours) deletes job temp folders
older than a day, runner logs older than two weeks, unused downloaded actions and tool versions; below 20 GB free it
also deletes the build folder of the last job.

Removal: `launchctl bootout gui/$(id -u)/com.agent-herder.mac-intel-ci` and the same for `-clean`; in `~/herder-ci/runner`
`./config.sh remove --token <removal token from the same API with removal-token>`; delete `~/herder-ci` and the two
links in `~/Library/LaunchAgents`.

The Mac Mini (Intel) becomes a second one the same way: `install.sh` and `register.sh` there with another `--name`;
the label `mac-intel` is the same, so the variable does not change.

## The watcher on server-100

    mkdir -p ~/.local/lib/mac-intel-ci && cp deploy/mac-intel-ci/watch.py ~/.local/lib/mac-intel-ci/
    cp deploy/mac-intel-ci/mac-intel-ci-watch.service deploy/mac-intel-ci/mac-intel-ci-watch.timer ~/.config/systemd/user/
    XDG_RUNTIME_DIR=/run/user/1000 systemctl --user daemon-reload
    XDG_RUNTIME_DIR=/run/user/1000 systemctl --user enable --now mac-intel-ci-watch.timer

It uses the `gh` login of the owner from the keyring; the journal of the user unit tells what it did:
`journalctl --user -u mac-intel-ci-watch.service -n 20`.
