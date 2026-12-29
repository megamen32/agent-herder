"""The actual lane declarations, with every external command replaced by a recorder."""
import collections
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "tests/native/browser_fixture_lanes.sh"


class Lanes(unittest.TestCase):
    def test_deepseek_sibling_sign_in_finishes_navigation_before_replying(self):
        source = (ROOT / "tests/native/chatgpt_stand/world.mjs").read_text()
        expected = 'await page.goto(' + chr(96) + 'https://' + '$' + '{HOST}/' + chr(96) + ', { waitUntil: "commit" })'
        self.assertIn(expected, source)
        self.assertIn("return console.log(JSON.stringify(true));", source)

    def test_independent_lanes_keep_every_fixture_and_its_arguments(self):
        with tempfile.TemporaryDirectory() as out:
            result = subprocess.run(
                ["bash", "-c", r'''
source "$0" __plan_probe
record() { printf '%s\t' "$@"; printf '\n'; }
smoke() { record smoke "$@"; }
run() {
    record run "$@"
    if [[ "$1" == xargs ]]; then
        while IFS= read -r scenario; do record recovery "$scenario"; done
    fi
}
for lane in "${lane_names[@]}"; do
    record lane "$lane"
    "lane_$lane"
done
''', str(SCRIPT)], cwd=ROOT, env={**os.environ, "BIN_DIR": "/fixture/bin", "OUT": out},
                text=True, capture_output=True, timeout=10,
            )
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [tuple(line.split("\t")[:-1]) for line in result.stdout.splitlines()]
        kinds = collections.defaultdict(list)
        smokes_by_lane = collections.defaultdict(list)
        lane = None
        for kind, *args in calls:
            kinds[kind].append(tuple(args))
            if kind == "lane":
                lane = args[0]
            elif kind == "smoke":
                smokes_by_lane[lane].append(tuple(args))
        self.assertEqual(kinds["lane"], [(x,) for x in ("delivery", "recovery", "dots", "sends", "pages", "closed_read", "pages_late")])
        self.assertEqual(smokes_by_lane["closed_read"], [("chatgpt_closed_tab_read_smoke.py", "browser-tabs-closed-tab-read")])
        expected_smokes = [
            ("browser_adapter_smoke.py", "browser-delivery-zai", "--extension", "--harness", "zai", "--surface", "mcp", "--content", "text", "--iterations", "1"),
            ("browser_adapter_smoke.py", "browser-stop-chatgpt", "--bezbrowser", "--harness", "chatgpt", "--surface", "mcp", "--content", "attachments", "--iterations", "1"),
            ("browser_adapter_smoke.py", "browser-recovery-zai-refusal", "--extension", "--recovery", "zai-refusal"),
            ("model_picker_smoke.py", "browser-model-picker"),
            ("dots_smoke.py", "browser-dots"),
            ("dots_smoke.py", "browser-dots-ru", "--locale", "ru"),
            ("bezbrowser_smoke.py", "browser-recovery-bezbrowser"),
            ("bezbrowser_tabs_smoke.py", "browser-tabs-ask", "--phase", "ask_manual", "--phase", "ask_wait"),
            ("bezbrowser_watchdog_smoke.py", "browser-tabs-watchdog"),
            ("deepseek_smoke.py", "browser-tabs-deepseek"),
        ] + [(f"chatgpt_{n}_smoke.py", f"browser-tabs-{n.replace('_', '-')}")
             for n in ("draft", "hydrate", "gone_tabs", "closed_tab_read", "receipt", "markup", "lost_end", "old_tab", "cut_stream", "extensions", "text_commands")]
        self.assertCountEqual(kinds["smoke"], expected_smokes)
        self.assertCountEqual(kinds["recovery"], [(n,) for n in ("success", "failed-retry", "lost-receipt", "lost-ack", "stale")])
        native = "tests/native/"
        expected_runs = [
            ("node", "--test", "crates/herder/src/adapters/chatgpt/native.test.mjs", "crates/herder/src/adapters/chatgpt/reload-guard.test.mjs", native + "extension_transport.test.mjs"),
            ("node", "--test", native + "fixture_model_picker.test.mjs", native + "fixture_dots.test.mjs", native + "fake_bezbrowser_core.test.mjs"),
            ("cargo", "test", "--locked", "--manifest-path", "crates/herder/Cargo.toml", "--test", "browser_registration", "auto_continue_repeat_notifies_parent_after_exactly_one_prompt", "--", "--ignored"),
            ("/usr/bin/python3", "-uB", "test_chatgpt_chain_stand.py"),
        ]
        ordinary = [args for args in kinds["run"] if args[0] != "xargs"]
        self.assertCountEqual(ordinary, expected_runs)
        recover = [args for args in kinds["run"] if args[0] == "xargs"]
        self.assertEqual(len(recover), 1)
        self.assertEqual(recover[0][:-1], ("xargs", "-P", "3", "-I{}", "/usr/bin/python3", "-uB", native + "browser_adapter_smoke.py", "--bin-dir", "/fixture/bin", "--bezbrowser", "--recovery", "{}", "--output"))
        self.assertTrue(recover[0][-1].endswith("/browser-recovery-{}"))


if __name__ == "__main__":
    unittest.main()
