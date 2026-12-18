#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
exec cargo run --quiet --locked --manifest-path scripts/arch-guard/Cargo.toml
