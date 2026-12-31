import json
import tempfile
import unittest
from pathlib import Path

import ci_marks


class CiMarksTest(unittest.TestCase):
    def test_parse_line_and_keys(self):
        mark = ci_marks.parse_line(
            "// CI-MARK frozen node-server size=L to=rust-server by=2027-02-01 "
            "done=test:rust_server -- move new work to Rust"
        )
        self.assertEqual(mark.kind, "frozen")
        self.assertEqual(mark.ident, "node-server")
        self.assertEqual(mark.keys["size"], "L")
        self.assertEqual(mark.keys["to"], "rust-server")
        self.assertEqual(mark.text, "move new work to Rust")

    def test_parse_manifest_and_scope(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "ci-marks.toml"
            path.write_text('''[[mark]]\nkind = "frozen"\nid = "server"\npaths = ["server/**"]\nsize = "M"\nto = "rust"\n''')
            marks = ci_marks.parse_manifest(path)
            self.assertEqual(marks[0].ident, "server")
            self.assertTrue(ci_marks.scope_of(marks[0], "server/routes.py"))
            self.assertFalse(ci_marks.scope_of(marks[0], "client/app.py"))

    def test_count_matches_and_states(self):
        mark = ci_marks.parse_line("# CI-MARK no-new-use names size=S to=capabilities sym=codex,opencode -- old names")
        self.assertEqual(ci_marks.count_matches(mark, 'codex\nother\nopencode\n'), 2)
        self.assertEqual(ci_marks.state_of(mark, today="2027-01-01"), "open")
        due = ci_marks.parse_line("# CI-MARK remove old size=S to=new by=2026-12-01 -- delete")
        self.assertEqual(ci_marks.state_of(due, today="2027-01-01"), "overdue")

    def test_pr_findings_rules_and_exemption(self):
        mark = ci_marks.parse_line("# CI-MARK frozen old size=S to=new -- replace it")
        findings = ci_marks.pr_findings([mark], [mark], "+old = added\n-old = removed\n")
        self.assertTrue(any("old" in finding for finding in findings))
        exempt = "CI-Mark-Exempt: old emergency repair\n"
        self.assertEqual(ci_marks.pr_findings([mark], [mark], "+old = added\n", exempt), [])

    def test_scan_report_is_jsonable(self):
        mark = ci_marks.parse_line("# CI-MARK change future size=M done=test:future -- build it")
        report = ci_marks.scan_report("repo", "abc", [mark], future_tests={"future": "not_run"})
        self.assertEqual(json.loads(json.dumps(report))["marks"][0]["id"], "future")


class CiMarksDeletionTest(unittest.TestCase):
    def test_deleting_mark_while_code_stays_is_red_but_deleting_code_is_green(self):
        mark = ci_marks.parse_line("# CI-MARK frozen old size=S to=new -- replace it", path="old.py", line_number=1)
        red = ci_marks.pr_findings([mark], [], "--- a/old.py\n+++ b/old.py\n-# CI-MARK frozen old size=S to=new -- replace it\n old = 1\n")
        self.assertTrue(red)
        green = ci_marks.pr_findings([mark], [], "--- a/old.py\n+++ b/old.py\n-# CI-MARK frozen old size=S to=new -- replace it\n-old = 1\n")
        self.assertEqual(green, [])


if __name__ == "__main__":
    unittest.main()
