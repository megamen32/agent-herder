#!/bin/bash
# Install the build lease from one herder release. Never touches a foreign file.
set -eu
here=$(dirname "$(readlink -f "$0")")
root=${BUILD_LEASE_INSTALL_ROOT:-$HOME/.local/share/agent-herder/build-lease}
source=${BUILD_LEASE_SOURCE:-$here/build_lease.py}
target=${BUILD_LEASE_INSTALL_DIR:-$root/current}
settings=${BUILD_LEASE_SETTINGS:-$HOME/.config/agent-herder/herder.env}
machine_config=${BUILD_LEASE_MACHINE_CONFIG:-$here/machines.json}
host=${BUILD_LEASE_HOST:-$(hostname -s)}

value=${BUILD_LEASE_ENABLED:-}
if [ -z "$value" ] && [ -f "$settings" ]; then
  value=$(sed -n 's/^[[:space:]]*BUILD_LEASE_ENABLED[[:space:]]*=[[:space:]]*//p' "$settings" | tail -n 1 | tr -d '"' | tr -d "'")
fi
value=${value:-1}
allowed=yes
if [ -f "$machine_config" ]; then
  allowed=$(python3 - "$machine_config" "$host" <<'PY'
import json, sys
with open(sys.argv[1]) as stream:
    print("yes" if json.load(stream).get(sys.argv[2]) is True else "no")
PY
  )
fi
active=yes
case "$value" in 0|false|no|off|OFF|False|NO) active=no;; esac
[ "$allowed" = yes ] || active=no
[ "${1:-sync}" = remove ] && active=no

if [ "$active" = yes ]; then
  mkdir -p "$target"
  cp "$source" "$target/build_lease.py"
  chmod 755 "$target/build_lease.py"
  runner=$target/build_lease.py
else
  runner=$root/disabled/build_lease.py
fi

owned() {
  resolved=$(readlink -f "$1" 2>/dev/null || true)
  case "$resolved" in
    "$root"/*/build_lease.py|"$here"/build_lease.py) return 0;;
    */deploy/build-keeper/build_lease.py|*/agents-projects/build-keeper/build_lease.py) return 0;;
    *) return 1;;
  esac
}

for path in "$HOME"/.local/bin/{cargo,go,npm,pnpm,yarn,npx} "$HOME"/bin/pytest; do
  own=no; owned "$path" && own=yes || true
  if [ "$active" = no ]; then
    [ "$own" = no ] || rm -f "$path"
  elif [ "$own" = no ] && { [ -e "$path" ] || [ -L "$path" ]; }; then
    echo "left alone, not ours: $path"
  else
    mkdir -p "$(dirname "$path")" && ln -sfn "$runner" "$path"
  fi
done
