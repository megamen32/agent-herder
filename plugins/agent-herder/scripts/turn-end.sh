#!/bin/sh
# Stop hook of Codex and Claude Code. It starts the program of the running
# herder, so a rollout of herder updates the behaviour and this file stays as it
# is: Codex asks its user to confirm the hook again after any change of the plugin.
# Never keeps a session from ending: without herder, or on any fault, it says {}.
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
pid=$(systemctl --user show agent-herder.service -p MainPID --value 2>/dev/null)
answer=$(timeout 5 "/proc/${pid:-0}/exe" --turn-end 2>/dev/null) || answer='{}'
printf '%s\n' "$answer"
