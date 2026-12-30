#!/bin/sh
# Install the helpers shipped in an Agent Herder release.
# Usage: install-helpers.sh RELEASE_DIR AGENT_HERDER_HOME
set -eu

release=${1:?release directory is required}
home=${2:?Agent Herder home is required}
manifest=$release/helpers/manifest.tsv
[ -f "$manifest" ] || exit 0

dest=$home/helpers
mkdir -p "$dest"

# A previous hand install used /tmp. Preserve it, but make the durable location
# authoritative before anything starts reading it.
for old in /tmp/own-links "${TMPDIR:-/tmp}/own-links"; do
    [ -e "$old" ] || continue
    [ "$old" = "$dest/own-links-watch" ] && continue
    mkdir -p "$dest/own-links-watch"
    cp -a "$old"/. "$dest/own-links-watch/" 2>/dev/null || true
done

while IFS='\t' read -r name source target; do
    case "$name" in ''|'#'*) continue ;; esac
    [ -f "$release/$source" ] || continue
    mkdir -p "$dest/$(dirname "$target")"
    install -m 0755 "$release/$source" "$dest/$target"
done < "$manifest"

printf 'helpers installed in %s\n' "$dest"

