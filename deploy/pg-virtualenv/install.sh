#!/bin/sh
# Puts the guarded pg_virtualenv before the system's one, for this user only.
# Undo: install.sh remove
set -eu
link="$HOME/.local/bin/pg_virtualenv"
here=$(cd "$(dirname "$0")" && pwd)
if [ "${1:-}" = remove ]; then
    [ "$(readlink "$link" || true)" != "$here/pg_virtualenv_guard.py" ] || rm "$link"
    exit 0
fi
[ ! -e "$link" ] || [ -L "$link" ] || { echo "$link exists and is not ours" >&2; exit 1; }
mkdir -p "$HOME/.local/bin"
ln -sfn "$here/pg_virtualenv_guard.py" "$link"
