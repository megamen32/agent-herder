#!/usr/bin/env bash
# Deterministic local-start producer. Logs and exit/tree receipts are retained by
# ExecutionStore; everything written here is reproducible scratch.
set -euo pipefail
if [[ $# != 2 || "$1" != /*/Cargo.toml ]]; then
  printf 'usage: cargo-scratch-gate.sh ABSOLUTE/Cargo.toml {check-bins|scratch-policy-tests}\n' >&2
  exit 64
fi
case "$2" in
  check-bins) gate=(check --locked --manifest-path "$1" --bins) ;;
  scratch-policy-tests) gate=(test --locked --manifest-path "$1" --lib process::scratch) ;;
  *) printf 'unsupported deterministic Cargo gate\n' >&2; exit 64 ;;
esac
: "${HERDER_EXECUTION_REF:?run through the native process_completion local start}"
: "${HERDER_SCRATCH_DIR:?an installed scratch policy and byte admission are required}"
[[ "$HERDER_EXECUTION_REF" =~ ^exec-[0-9a-f]{64}$ ]]
scratch_name=$(basename -- "$HERDER_SCRATCH_DIR")
[[ "$scratch_name" == "exec-${HERDER_EXECUTION_REF:5:24}" || "$scratch_name" == "$HERDER_EXECUTION_REF" ]]
mkdir -m 700 -p -- "$HERDER_SCRATCH_DIR/target" "$HERDER_SCRATCH_DIR/build" "$HERDER_SCRATCH_DIR/tmp"
export CARGO_TARGET_DIR="$HERDER_SCRATCH_DIR/target"
export CARGO_BUILD_BUILD_DIR="$HERDER_SCRATCH_DIR/build"
export TMPDIR="$HERDER_SCRATCH_DIR/tmp"
printf 'native scratch gate: execution=%s target=%s build=%s tmp=%s\n' \
  "$HERDER_EXECUTION_REF" "$CARGO_TARGET_DIR" "$CARGO_BUILD_BUILD_DIR" "$TMPDIR"
exec cargo "${gate[@]}"
