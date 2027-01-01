#!/bin/bash
# The GitHub Actions runner of agent-herder on an Intel Mac, as the ordinary user, all in one folder.
# Everything comes from the internet; nothing needs sudo. register.sh does the one step that needs a token.
# deploy/mac-intel-ci/README.md
set -euo pipefail
export LANG=en_US.UTF-8
root="${HERDER_CI_DIR:-$HOME/herder-ci}"
here="$(cd "$(dirname "$0")" && pwd)"
REPOSITORY=https://github.com/megamen32/agent-herder

[ "$(uname -s)" = Darwin ] && [ "$(uname -m)" = x86_64 ] || { echo "An Intel Mac is expected, this is $(uname -sm)"; exit 1; }
xcode-select -p >/dev/null 2>&1 || { echo "Command Line Tools are missing: xcode-select --install (needs the owner once)"; exit 1; }
for tool in git python3 cc curl tar shasum; do
  command -v "$tool" >/dev/null || { echo "Missing on this Mac: $tool"; exit 1; }
done
mkdir -p "$root/runner" "$root/logs" "$root/launchd"

# 1. The runner itself, the newest release, checked against the sum its release notes name.
if [ ! -x "$root/runner/run.sh" ]; then
  read -r version sha <<<"$(curl -fsSL https://api.github.com/repos/actions/runner/releases/latest | python3 -c '
import json, re, sys
release = json.load(sys.stdin)
print(release["tag_name"].lstrip("v"), re.search(r"BEGIN SHA osx-x64 -->([0-9a-f]{64})", release["body"]).group(1))')"
  archive="actions-runner-osx-x64-$version.tar.gz"
  curl -fsSL -o "$root/$archive" "https://github.com/actions/runner/releases/download/v$version/$archive"
  printf '%s  %s\n' "$sha" "$root/$archive" | shasum -a 256 -c - >/dev/null
  tar -xzf "$root/$archive" -C "$root/runner" && rm -f "$root/$archive"
  echo "runner $version"
fi

# 2. Rust, in the same folder; the toolchain is the one rust-toolchain.toml of the repository names.
export CARGO_HOME="$root/cargo" RUSTUP_HOME="$root/rustup"
if [ ! -x "$root/cargo/bin/cargo" ]; then
  tool="$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$here/../../rust-toolchain.toml" 2>/dev/null || true)"
  curl -fsSL https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal \
    --default-toolchain "${tool:-stable}" >/dev/null
fi
"$root/cargo/bin/cargo" --version

# 3. The hook, the clean-up and the two launchd jobs; the runner's one is loaded by register.sh.
cp "$here/guard-job.sh" "$here/guard.py" "$here/clean-work.sh" "$here/register.sh" "$root/"
chmod +x "$root/guard-job.sh" "$root/clean-work.sh" "$root/register.sh"
agents="$HOME/Library/LaunchAgents"
mkdir -p "$agents"
for name in com.agent-herder.mac-intel-ci com.agent-herder.mac-intel-ci-clean; do
  sed "s|@HOME@|$HOME|g" "$here/$name.plist" >"$root/launchd/$name.plist"
  plutil -lint "$root/launchd/$name.plist" >/dev/null
  ln -sfn "$root/launchd/$name.plist" "$agents/$name.plist"
done
uid="$(id -u)"
launchctl bootout "gui/$uid/com.agent-herder.mac-intel-ci-clean" 2>/dev/null || true
launchctl bootstrap "gui/$uid" "$agents/com.agent-herder.mac-intel-ci-clean.plist"
bash "$root/clean-work.sh"

echo "Ready in $root. Register with:  printf '%s\\n' \"\$TOKEN\" | bash $root/register.sh"
echo "The token:  gh api -X POST repos/megamen32/agent-herder/actions/runners/registration-token --jq .token  (one hour, used once)"
