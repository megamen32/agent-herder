#!/usr/bin/env bash
# Run only on a GitHub-hosted CI machine, after the candidate release build.
set -euo pipefail

candidate="$(realpath "${1:?candidate binaries directory required}")"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cd "$(git rev-parse --show-toplevel)"
last="$(gh api --paginate "repos/$GH_REPO/releases?per_page=100" --jq '.[] | select(.draft == false) | .tag_name' |
    PYTHONPATH=scripts python3 -B -c 'import sys; from release_channel import last_numbered; print(last_numbered(sys.stdin.read().split()))')"
test -n "$last"
echo "Compatibility baseline: $last, compared with $(cat "$candidate/VERSION")"

asset=agent-herder-x86_64-unknown-linux-gnu.tar.gz
gh release download "$last" --repo "$GH_REPO" --pattern "$asset" --pattern "$asset.sha256" --dir "$work"
(
    cd "$work"
    sha256sum --strict -c "$asset.sha256"
    tar -xzf "$asset"
)
test "$(cat "$work/agent-herder/SOURCE_SHA")" = "$(git rev-parse "$last^{commit}")"
released="$work/agent-herder/bin"
contract="$released/herder_ahap_mcp"
if [[ ! -x "$contract" ]]; then
    # The first numbered trial shipped ZCode but not the contract printer.
    # Generate the baseline from that exact tag, not from HEAD or mutable dev.
    mkdir "$work/source"
    git archive "$last" | tar -xf - -C "$work/source"
    CARGO_PROFILE_DEV_DEBUG=0 CARGO_TARGET_DIR="$work/contract" \
        cargo build --locked --manifest-path "$work/source/crates/herder/Cargo.toml" --bin herder_ahap_mcp
    contract="$work/contract/debug/herder_ahap_mcp"
fi

"$contract" --contract > "$work/released.json"
"$candidate/herder_ahap_mcp" --contract > "$work/candidate.json"
python3 -B scripts/compatibility_contract.py "$work/released.json" "$work/candidate.json"
PYTHONPATH="$PWD/scripts" python3 -uB tests/native/release_pair.py \
    "$released" "$candidate" "$work/released.json" "$work/candidate.json"
