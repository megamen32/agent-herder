#!/usr/bin/env bash
# Build the wire probes from the two source revisions. Test against the
# published Linux binaries, never against a locally reconstructed release.
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -f crates/herder/src/bin/version_compat_peer.rs; git worktree remove --force "$tmp/old" 2>/dev/null || true; rm -rf "$tmp"' EXIT
repo=$(pwd)
target="$repo/target-compat"
tag=$(gh api --paginate "repos/$GITHUB_REPOSITORY/releases?per_page=100" \
        --jq '.[] | select(.draft|not) | .tag_name' |
    PYTHONPATH=scripts python3 -c 'import sys; from release_channel import parse_version; print(max(filter(parse_version, sys.stdin.read().split()), key=parse_version, default=""))')
test -n "$tag"
echo "Compatibility baseline: $tag"
asset=agent-herder-x86_64-unknown-linux-gnu.tar.gz
gh release download "$tag" --repo "$GITHUB_REPOSITORY" --dir "$tmp" \
  --pattern "$asset" --pattern "$asset.sha256"
(cd "$tmp" && sha256sum -c "$asset.sha256" && tar -xzf "$asset")
test "$(cat "$tmp/agent-herder/SOURCE_SHA")" = "$(git rev-parse "$tag^{commit}")"
released="$tmp/agent-herder/bin"
git worktree add --detach "$tmp/old" "$tag"
probe=crates/herder/tests/fixtures/version_compat_peer.rs
# Both probes invoke the version-specific production OwnerHttp. The first RC
# did not ship herder_ahap_mcp, so build that exact tag's bridge if needed.
cp "$probe" "$tmp/old/crates/herder/src/bin/version_compat_peer.rs"
cp "$probe" crates/herder/src/bin/version_compat_peer.rs
old_bridge="$released/herder_ahap_mcp"
old_bins=(--bin version_compat_peer)
if [[ ! -x "$old_bridge" ]]; then
    old_bins+=(--bin herder_ahap_mcp)
    old_bridge="$tmp/old-bridge"
fi
(cd "$tmp/old" && cargo build --locked --target-dir "$target" \
    --manifest-path crates/herder/Cargo.toml "${old_bins[@]}")
cp "$target/debug/version_compat_peer" "$tmp/old-peer"
if [[ ! -x "$old_bridge" ]]; then cp "$target/debug/herder_ahap_mcp" "$old_bridge"; fi
cargo build --locked --target-dir "$target" --manifest-path crates/herder/Cargo.toml \
    --bin version_compat_peer --bin herder_ahap_mcp --bin herder_zcode_ahap
cargo build --locked --target-dir "$target" --manifest-path crates/herder-http/Cargo.toml --bin herder-http
cargo build --locked --target-dir "$target" --manifest-path deploy/fleet/owner-bootstrap/Cargo.toml
python3 -B tests/native/release_compatibility.py --released "$released" \
    --old-bridge "$old_bridge" --old-peer "$tmp/old-peer" \
    --new "$target/debug" --new-peer "$target/debug/version_compat_peer"
