#!/bin/sh
# Usage: pull.sh SSH_ALIAS ACCOUNT_MAP_JSON
# Map quota cache keys to [display name, plan type]. Keep this map local.
set -eu
host=${1:?SSH alias required}
accounts=${2:?account map JSON required}
here=$(dirname "$0")
dir=${LIMIT_READINGS_DIR:-$HOME/.local/state/agent-herder/limit-readings}
mkdir -p "$dir"
umask 077
tmp=$(mktemp "$dir/.reading.XXXXXXXX")
trap 'rm -f "$tmp"' EXIT
encoded=$(base64 < "$accounts" | tr -d '\n')
timeout 30 ssh -T -o BatchMode=yes -o ConnectTimeout=8 -- "$host" python3 -I - "$encoded" < "$here/remote.py" > "$tmp"
[ -s "$tmp" ] || exit 1
mv -f "$tmp" "$dir/remote.json"
