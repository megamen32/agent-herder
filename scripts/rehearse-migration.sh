#!/usr/bin/env bash
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
cache=/home/roomhacker/.cache/hx-rust-migration
out=/home/roomhacker/herder-artifacts/hx-rust-migration
mkdir -p "$out" "$cache"
export CARGO_HOME="$cache/cargo" CARGO_TARGET_DIR="$cache/target" CARGO_PROFILE_DEV_DEBUG=0
cargo build --locked --manifest-path crates/herder/Cargo.toml --bin herder_native_stdio
cargo build --locked --manifest-path deploy/fleet/owner-bootstrap/Cargo.toml
run=$(mktemp -d "$out/run-XXXXXXXX")
mkdir -m 700 "$run/herder-owner-home"
deps=$(git rev-parse --path-format=absolute --git-common-dir)
export NODE_PATH="${deps%/.git}/node_modules"
esbuild scripts/migration-rehearsal/reader.cjs --bundle --platform=node --packages=external --outfile="$run/reader.cjs"
timeout 90s python3 scripts/migration-rehearsal/run.py "$run" | tee "$run/rehearsal.txt"
cp "$run/rehearsal.txt" "$out/.report-${run##*/}"
mv "$out/.report-${run##*/}" "$out/rehearsal.txt"
# Publish the complete evidence before returning a failed migration verdict.
! grep -q '^FAIL  ' "$run/rehearsal.txt"
