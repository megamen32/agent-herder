#!/bin/bash
# Registers the runner with the repository and starts it under launchd.
# The registration token comes on standard input, so that it stays out of command lines and logs:
#   printf '%s\n' "$TOKEN" | bash register.sh      (README.md: it lives one hour and is used once)
set -euo pipefail
root="${HERDER_CI_DIR:-$HOME/herder-ci}"
IFS= read -r token
[[ "$token" =~ ^[A-Za-z0-9]{16,}$ ]] || { echo "No registration token on standard input"; exit 1; }
[ -x "$root/runner/config.sh" ] || { echo "Run install.sh first"; exit 1; }

export PATH="$root/cargo/bin:$PATH" CARGO_HOME="$root/cargo" RUSTUP_HOME="$root/rustup"
cd "$root/runner"
# env.sh of the runner writes this PATH into .path, which every job then gets.
./config.sh --unattended --url https://github.com/megamen32/agent-herder --token "$token" \
  --name mac-intel --labels mac-intel --replace --work _work
unset token

plist="$HOME/Library/LaunchAgents/com.agent-herder.mac-intel-ci.plist"
launchctl bootout "gui/$(id -u)/com.agent-herder.mac-intel-ci" 2>/dev/null || true
launchctl bootstrap "gui/$(id -u)" "$plist"
sleep 5
launchctl print "gui/$(id -u)/com.agent-herder.mac-intel-ci" | grep -E 'state|pid' | head -3
tail -n 5 "$root/logs/runner.log"
