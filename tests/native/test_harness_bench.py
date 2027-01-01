"""Pure rules of the harness comparison: reading usage and summing it up."""
import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts/harness-bench"))
import bench  # noqa: E402


class HarnessBench(unittest.TestCase):
    def test_opencode_prompt_includes_cached_tokens(self):
        step = {"part": {"tokens": {"input": 10, "output": 3, "reasoning": 2, "cache": {"read": 100, "write": 5}}}}
        lines = [json.dumps(step), "not json", json.dumps({"part": {}}), json.dumps(step)]
        self.assertEqual(bench.opencode_usage(lines), dict(prompt=230, cached=200, output=10, calls=2))

    def test_fastagent_usage_reads_final_metrics(self):
        metrics = {"total_prompt_tokens": 50, "total_cached_tokens": 40, "total_completion_tokens": 7, "extra": {"llm_usage_observed_call_count": 3}}
        self.assertEqual(bench.fastagent_usage({"final_metrics": metrics}), dict(prompt=50, cached=40, output=7, calls=3))
        self.assertEqual(bench.fastagent_usage({})["prompt"], None)

    def test_a_commit_without_tests_is_refused(self):
        self.assertEqual(bench.test_files(["a.py", "tests/a_test.py"], "abc"), ["tests/a_test.py"])
        with self.assertRaises(ValueError): bench.test_files(["a.py"], "abc")

    def test_test_command_follows_the_file_kind(self):
        self.assertEqual(bench.test_command("a/test_x.py"), ["python3", "a/test_x.py"])
        self.assertEqual(bench.test_command("a/x.test.mjs")[:2], ["node", "--test"])
        self.assertIn("vitest", bench.test_command("a/x.test.ts"))

    def test_prompt_names_tests_and_files(self):
        text = bench.prompt("Title", ["src.py"], ["test_src.py"])
        for part in ("Title", "src.py", "test_src.py", "Do not change the tests"): self.assertIn(part, text)

    def test_command_per_harness(self):
        self.assertIn("--trajectory-output", bench.command("fastagent", "m", Path("/w"), "t", Path("/l")))
        self.assertEqual(bench.command("opencode-clean", "m", Path("/w"), "t", Path("/l"))[0], "opencode")
        with self.assertRaises(ValueError): bench.command("other", "m", Path("/w"), "t", Path("/l"))

    def test_passing_judge_is_not_clean_harness_completion(self):
        base = dict(harness="fastagent", model="glm-fixture", seconds=10, passed=True)
        rows = [dict(base, ended="exit", code=0), dict(base, ended="exit", code=1),
                dict(base, ended="timeout", code=None), dict(base, ended="cap", code=1), dict(base),
                dict(base, ended="exit", code=0, passed=False)]
        report = bench.summary(rows).splitlines()
        self.assertEqual(report[0].split()[-5:], ["clean", "timeout", "cap", "nonzero", "unknown"])
        self.assertEqual(report[1].split()[2], "5/6")
        self.assertEqual(report[1].split()[-5:], ["1/6", "1", "1", "1", "1"])

    def test_summary_counts_a_run_without_usage_only_as_a_result(self):
        base = dict(harness="fastagent", model="m", seconds=10)
        rows = [dict(base, passed=True, prompt=100, cached=80, output=4, calls=2), dict(base, passed=False)]
        self.assertEqual(bench.summary(rows).splitlines()[1].split(), ["fastagent", "m", "1/2", "10", "100", "20", "4", "2.0", "0/2", "0", "0", "0", "2"])


if __name__ == "__main__": unittest.main()
