#!/usr/bin/env bash
# Build the previous core (from #2099, before #2158 mounted AHAP workflows)
# and keep its executable when Cargo builds the current one.
set -euo pipefail
umask 077
cd "$(git rev-parse --show-toplevel)"
repo=$PWD
previous=32f2bf6e154d2a33dbd8f84b29c68e9221cc0674
tmp=$(mktemp -d)
trap 'git -C "$repo" worktree remove "$tmp/previous" 2>/dev/null || true; rm -rf "$tmp"' EXIT
if ! git cat-file -e "$previous^{commit}"; then
    git fetch --no-tags --depth=1 origin "$previous"
fi
git worktree add --detach "$tmp/previous" "$previous"
CARGO_TARGET_DIR=$(realpath -m "\${CARGO_TARGET_DIR:-target}")
export CARGO_TARGET_DIR
(
    cd "$tmp/previous"
    cargo build --locked --manifest-path crates/herder/Cargo.toml --bin herder_native_stdio
)
install -m 700 "$CARGO_TARGET_DIR/debug/herder_native_stdio" "$tmp/herder_native_stdio"
HERDER_PRE_AHAP_WORKFLOW_BINARY="$tmp/herder_native_stdio" \
    cargo test --locked --manifest-path crates/herder/Cargo.toml --test launcher_scoped_profile \
        -- --ignored --exact fast_agent_workflow::ahap_workflow_run_survives_rollback
