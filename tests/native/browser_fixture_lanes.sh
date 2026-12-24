#!/usr/bin/env bash
# The browser fixture of CI: three lanes at once on one machine. The scenarios mostly wait for timers, each has its
# own home, browser and random ports; the only shared place, herder's tab lock in /run/user/<uid>, is private per lane.
# Usage: BIN_DIR=<cargo debug dir> OUT=<receipts dir> browser_fixture_lanes.sh            all lanes
#        BIN_DIR=... OUT=... browser_fixture_lanes.sh recovery|sends|pages                 one lane, in this namespace
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${BIN_DIR:?}" "${OUT:?}"
native=tests/native

smoke() { # <script> <receipt name> [args...]
  local script=$1 receipt=$2; shift 2
  echo "== $receipt"
  /usr/bin/python3 -uB "$native/$script" --bin-dir "$BIN_DIR" "$@" --output "$OUT/$receipt"
}

lane_recovery() {
  node --test crates/herder/src/adapters/chatgpt/native.test.mjs
  local harness
  for harness in chatgpt zai; do
    smoke browser_adapter_smoke.py "browser-delivery-$harness" --extension \
      --harness "$harness" --surface mcp --content text --iterations 1
  done
  # Mostly a wait for a recovery scan, so three run at once.
  printf '%s\n' success failed-retry lost-receipt lost-ack stale zai-refusal | xargs -P 3 -I{} \
    /usr/bin/python3 -uB "$native/browser_adapter_smoke.py" --bin-dir "$BIN_DIR" --extension --recovery {} \
      --output "$OUT/browser-recovery-{}"
}

lane_sends() {
  node --test "$native/fixture_model_picker.test.mjs" "$native/fixture_dots.test.mjs" "$native/fake_bezbrowser_core.test.mjs"
  smoke model_picker_smoke.py browser-model-picker
  smoke dots_smoke.py browser-dots
  smoke bezbrowser_smoke.py browser-recovery-bezbrowser
  cargo test --locked --manifest-path crates/herder/Cargo.toml --test browser_registration \
    auto_continue_repeat_notifies_parent_after_exactly_one_prompt -- --ignored
  # A full profile is asked, never hangs: ask_wait holds the create for the 60 s wait.
  smoke bezbrowser_tabs_smoke.py browser-tabs-ask --phase ask_manual --phase ask_wait
  smoke bezbrowser_watchdog_smoke.py browser-tabs-watchdog
}

lane_pages() {
  (cd "$native" && /usr/bin/python3 -uB test_chatgpt_chain_stand.py)
  local name
  for name in draft hydrate gone_tabs lost_end old_tab cut_stream; do
    smoke "chatgpt_${name}_smoke.py" "browser-tabs-${name//_/-}"
  done
}

if [ $# -gt 0 ]; then "lane_$1"; exit; fi

run_user="/run/user/$(id -u)"
declare -A pids
for lane in recovery sends pages; do
  bwrap --die-with-parent --dev-bind / / --tmpfs /run/user --perms 0700 --dir "$run_user" \
    "$PWD/$native/browser_fixture_lanes.sh" "$lane" > "$OUT/lane-$lane.log" 2>&1 &
  pids[$lane]=$!
done
failed=()
for lane in "${!pids[@]}"; do wait "${pids[$lane]}" || failed+=("$lane"); done
for lane in recovery sends pages; do
  echo "::group::lane $lane"; cat "$OUT/lane-$lane.log"; echo "::endgroup::"
done
if [ ${#failed[@]} -gt 0 ]; then echo "::error::failed lanes: ${failed[*]}"; exit 1; fi
