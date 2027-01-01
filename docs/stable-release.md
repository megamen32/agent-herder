# Stable by itself

The owner's decision of 31.12.2026: a dev build that passed the full CI and has worked on server-100 for two hours of
real work becomes a stable version `vX.Y.Z` without a model or a manual tag. Exactly the commit that ran is tagged;
commits that landed meanwhile go into the next version. The stable tag takes its number from the running
`X.Y.Z-dev.N+g<commit>`, not from a new version calculation at publication. If the number is already released,
bump the product version on main; the unnumbered or stale candidate does not hold rollouts.

## What counts as worked

`stable-release` checks the running `agent-herder.service` every minute (`scripts/stable_release.py`):

- the process is still the rollout receipt's commit, pid and invocation, with no crash restart and no rollback;
- the full CI of that exact commit on `main` is green;
- `/health` never failed during the observation;
- chats really worked: indexed chat messages, completed tasks and confirmed intents;
- delivery really worked: delivered callbacks, messages or wakes, with no unconfirmed or failed delivery (a provider
  refusal such as a trusted-device requirement is named and not counted as a herder fault);
- the hand-out really worked: completed runs that gave or closed items, with no failed run;
- two hours passed since the service started running this build.

A candidate with a fault (restart, rollback, failed health check, chat/delivery/hand-out fault) is rejected for good;
it is never published even if the same commit is started again.

Once a day, a candidate with green full CI can hold the `linux-dev-rollout` automation while it proves
two hours of real work. The workflow resumes automatic rollouts when the candidate is ready or rejected, or the
hold expires. A repair for a live fault can still go out immediately using the regular manual
[`herder-rollout apply <SHA>`](rollout.md) path; the hold applies only to the scheduled automation.

For the first stable release, the public bundle (`SOURCE_SHA` must be the candidate) and the notes must pass the
scan before a candidate can hold rollouts. The scan checks for secrets, private addresses (RFC1918, CGNAT,
link-local) and personal data (home paths, free-mail addresses, phone numbers). Any finding blocks that commit
and is reported in the journal; it never pauses rollouts.

After a fault found in a stable release the next version is `X.Y.Z+1` built from the released commit with repairs
only: `stable_release.py repair-check <base-tag> <base-sha> <head-sha>` verifies the range.

## Install on server-100

Copy the script and save the workflow recipe once:

```sh
install -Dm755 scripts/stable_release.py ~/.local/lib/stable-release/stable_release.py
install -Dm644 scripts/stable_release_scan.py scripts/release_channel.py scripts/release_reliability.py \
  scripts/herder_version.py ~/.local/lib/stable-release/
# pass deploy/workflows/stable-release.json to workflow_save on opencode-noticeplace-local
```

The workflow calls `$HOME/.local/lib/stable-release/stable_release.py tick` every minute. Its state is
`~/.local/state/agent-herder/stable-release.json`. The script pauses and resumes the `linux-dev-rollout`
automation over the local MCP door for the daily soak. `status` shows what it sees and changes nothing.
The release itself uses the existing `vX.Y.Z` tag workflow (full CI, package, attestation, notes) unchanged.
