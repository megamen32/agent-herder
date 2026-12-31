#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
python3 scripts/check_harness_names.py
exec cargo run --quiet --locked --manifest-path scripts/arch-guard/Cargo.toml
