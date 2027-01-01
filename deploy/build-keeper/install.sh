#!/bin/bash
# Keep the release payload independent of both a mutable checkout and a running herder.
set -eu
[ "$(uname -s)" = Linux ] || exit 0
here=$(dirname "$(readlink -f "$0")")
root=$HOME/.local/share/agent-herder/build-lease
settings=${BUILD_LEASE_SETTINGS:-$HOME/.config/agent-herder/herder.env}
host=${BUILD_LEASE_HOST:-$(hostname -s)}
action=${1:-sync}
runner=$root/active/build_lease.py

mkdir -p "$root"
exec 9>"$root/.install.lock"
flock -x -w 5 9

# Stage a complete release before publishing it. The command paths do not change between releases.
if [ "$action" = deploy ]; then
  sha=${2:-}
  [[ "$sha" =~ ^[0-9a-f]{40}$ ]] || { echo "invalid build lease source SHA" >&2; exit 1; }
  stage=$(mktemp -d "$root/.stage.XXXXXX")
  trap 'rm -rf -- "$stage"' EXIT
  mkdir -p "$root/releases"
  release=$root/releases/$sha
  if [ ! -d "$release" ]; then
    install -m 755 "$here/build_lease.py" "$stage/build_lease.py"
    install -m 644 "$here/build_lease_disk.py" "$stage/build_lease_disk.py"
    install -m 644 "$here/build_lease_remote.py" "$stage/build_lease_remote.py"
    install -m 644 "$here/machines.json" "$here/install.sh" "$stage/"
    mv -T -- "$stage" "$release"
    stage=$(mktemp -d "$root/.stage.XXXXXX")
  fi
  ln -s "releases/$sha" "$stage/active"
  mv -Tf -- "$stage/active" "$root/active"
fi

active=no
case "$action" in
  deploy|sync)
    # Unknown machines default to off. A missing or broken policy is reported to the rollout.
    policy=$here/machines.json
    [ ! -f "$root/active/machines.json" ] || policy=$root/active/machines.json
    active=$(python3 - "$policy" "$settings" "$host" <<'PY'
import json, sys
policy, settings, host = sys.argv[1:]
with open(policy) as stream:
    allowed = json.load(stream).get(host) is True
value = ""
try:
    with open(settings) as stream:
        for line in stream:
            key, _, content = line.partition("=")
            if key.strip() == "BUILD_LEASE_ENABLED":
                value = content.strip().strip('"').strip("'").lower()
except FileNotFoundError:
    pass
print("yes" if allowed and value not in {"0", "false", "no", "off"} else "no")
PY
    )
    # Plain sync without a registered release is supported for a checkout's manual install.
    [ -x "$runner" ] || runner=$here/build_lease.py
    [ "$active" = no ] || [ -x "$runner" ]
    ;;
  remove) ;;
  *) echo "unknown build lease install action: $action" >&2; exit 1;;
esac

owned() {
  [ -L "$1" ] || return 1
  case "$(readlink "$1")" in
    "$root/active/build_lease.py"|"$root/current/build_lease.py"|"$here/build_lease.py"|\
    "$HOME/agents-projects/build-keeper/build_lease.py"|\
    "$HOME/agents-projects/agent-herder/deploy/build-keeper/build_lease.py") return 0;;
    *) return 1;;
  esac
}

occupied() {
  [ -e "$1" ] || [ -L "$1" ]
}

pytest_local=$HOME/.local/bin/pytest
for path in "$HOME"/.local/bin/{cargo,go,npm,pnpm,yarn,npx,pytest} "$HOME"/bin/pytest; do
  if owned "$path"; then
    if [ "$active" = yes ] && [ "$(readlink "$path")" = "$runner" ]; then continue; fi
    rm -- "$path"
  elif occupied "$path"; then
    [ "$active" = no ] || echo "left alone, not ours: $path"
    continue
  elif [ "$path" = "$HOME/bin/pytest" ]; then
    # With a user-installed pytest in .local/bin, keep it as the real command.
    # A PATH with ~/bin first can use a managed wrapper there instead.
    if ! occupied "$pytest_local" || owned "$pytest_local"; then continue; fi
  fi
  if [ "$active" = yes ]; then
    mkdir -p "$(dirname "$path")"
    ln -sT -- "$runner" "$path"
  fi
done
