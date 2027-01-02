#!/bin/bash
# Stage a worker only. Nothing is launched or registered with GitHub.
set -euo pipefail
umask 077
[ "$(id -u)" -ne 0 ]
name="${1:?Usage: install.sh MACHINE arm64|x64 [JOBS] [NODE_BIN_DIR]}"
arch="${2:?arm64 or x64}"
jobs="${3:-2}"
node="${4:-/opt/homebrew/bin}"
[[ "$name" =~ ^[A-Za-z0-9][A-Za-z0-9-]*$ && "$jobs" =~ ^[1-4]$ && "$node" == /* ]]
case "$arch:$(uname -sm)" in
  'arm64:Darwin arm64') target=aarch64-apple-darwin ;;
  'x64:Darwin x86_64') target=x86_64-apple-darwin ;;
  *) echo 'Only the native architecture can be installed' >&2; exit 1 ;;
esac
root="$HOME/.herder-mac-ci"
here="$(cd "$(dirname "$0")" && pwd)"
[ ! -L "$root" ]
mkdir -p -m 700 "$root"
for file in worker.py provenance.py uninstall.sh; do
  install -m 700 "$here/$file" "$root/.$file.new"
  mv -f "$root/.$file.new" "$root/$file"
done
printf '%s\n' "$name" "$target" "$jobs" "$node" > "$root/.settings.new"
mv -f "$root/.settings.new" "$root/settings"
printf 'Staged %s (%s) in %s; no runner started.\n' "$name" "$target" "$root"
