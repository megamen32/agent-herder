#!/bin/bash
# Puts build_lease.py before the real build commands in PATH; run it on the machine itself.
# Undo: install.sh remove. Never touches a file that is not its own link.
set -eu
here=$(dirname "$(readlink -f "$0")")
for path in ~/.local/bin/{cargo,go,npm,pnpm,yarn,npx} ~/bin/pytest; do
  own=no; [ "$(readlink -f "$path" 2>/dev/null)" = "$here/build_lease.py" ] && own=yes
  if [ "${1:-}" = remove ]; then
    [ $own = no ] || rm "$path"
  elif [ $own = no ] && { [ -e "$path" ] || [ -L "$path" ]; }; then
    echo "left alone, not ours: $path"
  else
    mkdir -p "$(dirname "$path")" && ln -sfn "$here/build_lease.py" "$path"
  fi
done
