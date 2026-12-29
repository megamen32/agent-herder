#!/usr/bin/env bash
# The browser fixture of CI: seven lanes at once on one machine. The scenarios mostly wait for timers, each has its
# own home, browser and random ports; the only shared place, herder's tab lock in /run/user/<uid>, is private per lane.
# Usage: BIN_DIR=<cargo debug dir> OUT=<receipts dir> browser_fixture_lanes.sh            all lanes
#        BIN_DIR=... OUT=... browser_fixture_lanes.sh delivery|recovery|dots|sends|pages|closed_read|pages_late  one lane, in this namespace
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
: "${BIN_DIR:?}" "${OUT:?}"
native=tests/native
lane_names=(delivery recovery dots sends pages closed_read pages_late)

run() { "$@"; }

smoke() { # <script> <receipt name> [args...]
  local script=$1 receipt=$2; shift 2
  local started=$SECONDS
  echo "== $receipt"
  /usr/bin/python3 -uB "$native/$script" --bin-dir "$BIN_DIR" "$@" --output "$OUT/$receipt"
  echo "fixture-time $receipt $((SECONDS-started))s"
}

lane_delivery() {
  run node --test crates/herder/src/adapters/chatgpt/native.test.mjs crates/herder/src/adapters/chatgpt/reload-guard.test.mjs "$native/extension_transport.test.mjs"
  smoke browser_adapter_smoke.py browser-delivery-zai --extension --harness zai --surface mcp --content text --iterations 1
  # Exercise exact attachments and scoped stop on the same bridge as production.
  smoke browser_adapter_smoke.py browser-stop-chatgpt --bezbrowser --harness chatgpt --surface mcp --content attachments --iterations 1
  smoke browser_adapter_smoke.py browser-recovery-zai-refusal --extension --recovery zai-refusal
}

lane_recovery() {
  # Mostly a wait for a recovery scan, so three run at once.
  printf '%s\n' success failed-retry lost-receipt lost-ack stale | run xargs -P 3 -I{} \
    /usr/bin/python3 -uB "$native/browser_adapter_smoke.py" --bin-dir "$BIN_DIR" --bezbrowser --recovery {} \
      --output "$OUT/browser-recovery-{}"
}

lane_dots() {
  run node --test "$native/fixture_model_picker.test.mjs" "$native/fixture_dots.test.mjs" "$native/fake_bezbrowser_core.test.mjs"
  smoke model_picker_smoke.py browser-model-picker
  smoke dots_smoke.py browser-dots
  smoke dots_smoke.py browser-dots-ru --locale ru
}

lane_sends() {
  smoke bezbrowser_smoke.py browser-recovery-bezbrowser
  run cargo test --locked --manifest-path crates/herder/Cargo.toml --test browser_registration \
    auto_continue_repeat_notifies_parent_after_exactly_one_prompt -- --ignored
  # A full profile is asked, never hangs: ask_wait holds the create for the 60 s wait.
  smoke bezbrowser_tabs_smoke.py browser-tabs-ask --phase ask_manual --phase ask_wait
  smoke bezbrowser_watchdog_smoke.py browser-tabs-watchdog
}

lane_pages() {
  (cd "$native" && run /usr/bin/python3 -uB test_chatgpt_stand_world.py)
  (cd "$native" && run /usr/bin/python3 -uB test_chatgpt_chain_stand.py)
  local name
  for name in archive draft hydrate gone_tabs receipt text_commands; do
    smoke "chatgpt_${name}_smoke.py" "browser-tabs-${name//_/-}"
  done
}

# This fixture waits for several independent read deadlines (202 s in run 52027309613).
lane_closed_read() {
  smoke chatgpt_closed_tab_read_smoke.py browser-tabs-closed-tab-read
}

lane_pages_late() {
  local name
  for name in markup lost_end old_tab cut_stream extensions; do
    smoke "chatgpt_${name}_smoke.py" "browser-tabs-${name//_/-}"
  done
  smoke deepseek_smoke.py browser-tabs-deepseek
}

# The plan test sources only these declarations; the executed CI path always runs its real commands.
if (return 0 2>/dev/null); then return 0; fi

if [ $# -gt 0 ]; then
  lane_started=$SECONDS
  chosen_lane=$1
  trap 'echo "lane-time $chosen_lane $((SECONDS-lane_started))s"' EXIT
  "lane_$chosen_lane"
  exit
fi
/usr/bin/python3 -uB "$native/test_browser_fixture_lanes.py"

# A mount namespace only: in a user namespace / is owned by "nobody" and herder's ownership checks refuse it.
as_root=(); [ "$(id -u)" = 0 ] || as_root=(sudo -E env "PATH=$PATH" "HOME=$HOME")
private_run_user='mount -t tmpfs -o mode=0755 tmpfs /run/user && install -d -m 0700 -o "$1" -g "$2" "/run/user/$1" &&
  exec setpriv --reuid "$1" --regid "$2" --init-groups "${@:3}"'
declare -A pids
for lane in "${lane_names[@]}"; do
  "${as_root[@]}" unshare --mount bash -c "$private_run_user" lane "$(id -u)" "$(id -g)" \
    "$PWD/$native/browser_fixture_lanes.sh" "$lane" > "$OUT/lane-$lane.log" 2>&1 &
  pids[$lane]=$!
done
failed=()
for lane in "${!pids[@]}"; do wait "${pids[$lane]}" || failed+=("$lane"); done
for lane in "${lane_names[@]}"; do
  echo "::group::lane $lane"; cat "$OUT/lane-$lane.log"; echo "::endgroup::"
done
if [ ${#failed[@]} -gt 0 ]; then echo "::error::failed lanes: ${failed[*]}"; exit 1; fi
