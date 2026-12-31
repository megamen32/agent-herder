#!/bin/sh
# Appends the new requests of OpenCodex on another machine to
# ~/.local/state/agent-herder/limit-readings/requests/<day>.jsonl
# (docs/limit-readings.md). Beside this file: requests.py and accounts.json,
#   [{"name":"…","label":"<prefix in model ids>","quota":"<key in codex-quota-cache.json>"}]
# Usage: requests.sh <ssh host>
set -eu
here=$(dirname "$0")
dir="$HOME/.local/state/agent-herder/limit-readings/requests"
mkdir -p "$dir"
exec 9> "$dir/.lock"
flock -n 9 || exit 0
offset=$(cat "$dir/.offset" 2>/dev/null || echo 0)
since=$(($(date +%s) - 15 * 86400))000
accounts=$(tr -d '\n' < "$here/accounts.json")
new="$dir/.new"
timeout 100 ssh -C -T -o BatchMode=yes -o ConnectTimeout=8 "$1" \
    "python3 -I - $offset $since '$accounts'" < "$here/requests.py" > "$new"
next=$(head -n 1 "$new")
case "$next" in "#"[0-9]*) ;; *) echo "no answer" >&2; exit 1 ;; esac
tail -n +2 "$new" >> "$dir/$(date +%F).jsonl"
echo "${next#\#}" > "$dir/.offset"
rm -f "$new"
find "$dir" -name '*.jsonl' -mtime +16 -delete
