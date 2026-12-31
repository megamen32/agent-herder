#!/bin/bash
# Deletes what old jobs left behind; launchd runs it every six hours and install.sh once.
set -euo pipefail
root="${HERDER_CI_DIR:-$HOME/herder-ci}"
work="$root/runner/_work"

old() { # folder, days: what lies directly in it and is older than that
  [ -d "$1" ] && find "$1" -mindepth 1 -maxdepth 1 -mtime "+$2" -exec rm -rf {} +
}
old "$work/_temp" 1          # the release archives of jobs, a few hundred MB each
old "$root/runner/_diag" 14  # the logs of the runner
old "$work/_actions" 30      # downloaded actions and tool versions; a job downloads them again
old "$work/_tool" 30

# Below 20 GB free the build folder of the last job goes first; the next job builds it anew.
if [ "$(df -g "$root" | awk 'NR==2 {print $4}')" -lt 20 ]; then
  rm -rf -- "$work"/*/target-rust-core "$work"/_temp/*
fi
df -h "$root" | tail -1
