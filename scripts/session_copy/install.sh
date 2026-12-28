#!/bin/sh
# Install or update the copy of agent sessions as the current user, no root needed.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
units=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
install -D -m 0644 "$here/session_copy.py" "$HOME/.local/lib/agent-session-copy/session_copy.py"
install -D -m 0644 "$here/agent-session-copy.service" "$units/agent-session-copy.service"
install -D -m 0644 "$here/agent-session-copy.timer" "$units/agent-session-copy.timer"
systemctl --user daemon-reload
systemctl --user enable --now agent-session-copy.timer
