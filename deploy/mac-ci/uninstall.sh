#!/bin/bash
# Disable new starts; let an existing foreground job finish before removal.
set -euo pipefail
root="$(cd "$(dirname "$0")" && pwd -P)"
: > "$root/disabled"
exec /usr/bin/python3 "$root/worker.py" uninstall
