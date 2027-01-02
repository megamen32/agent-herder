import datetime as dt
import json
from collections import Counter
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import textwrap
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import ci_marks as ci

FROZEN = "# CI-MARK frozen old size=S to=new.py -- retire old code\n"
COUNTED = """[[mark]]
kind = "no-new-use"
id = "counted"
count = 'Old\\('
in = ["app/**/*.py"]
to = "New"
size = "M"
"""


class PureTests(unittest.TestCase):
    def test_touch_and_brief_lines_filter_marks_and_select_scope(self):
        frozen = ci.Mark("frozen", "old", {"size": "S", "to": "new.py"},
                         path="old.py", text="retire")
        duplicate = ci.Mark("remove", "duplicate", {"size": "S", "to": "replacement.py"},
                            path="legacy.py", text="retire")
        duplicate_again = ci.Mark("remove", "duplicate", {"size": "S", "to": "replacement.py"},
                                  path="legacy.py", text="retire")
        invalid = ci.Mark("frozen", "bad", {"size": "S"}, path="bad.py", text="retire")
        self.assertEqual(ci.touch_lines([frozen, invalid], "old.py"), [
            "CI mark old: old.py is marked frozen; new work goes to new.py.",
        ])
        self.assertEqual(ci.touch_lines([frozen], "other.py"), [])
        self.assertEqual(ci.touch_lines([duplicate, duplicate_again], "legacy.py"), [])
        self.assertEqual(ci.brief_lines([frozen, duplicate, duplicate_again, invalid],
                                        ["old.py"], {"old.py": "", "else.py": ""}), [
            "CI mark old: old.py is marked frozen; new work goes to new.py.",
        ])
        scoped = ci.Mark("remove", "scoped", {"size": "M", "to": "replacement.py"},
                         path=ci.MANIFEST, paths=("app/**/*.py",), text="retire")
        self.assertEqual(ci.brief_lines([scoped], ["app"], {}), [
            "CI mark scoped: app/**/*.py is marked remove; new work goes to replacement.py.",
        ])

    def assertRule(self, rule, base, head, text=""):
        findings, _ = ci.pr_findings(base, head, text)
        self.assertTrue(any(f"({rule}," in line for line in findings), findings)
        return "\n".join(findings)

    def test_touch_cli_warns_only_for_frozen_or_remove_paths(self):
        env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            subprocess.run(["git", "init", "-q"], cwd=root, env=env, check=True)
            (root / "old.py").write_text(FROZEN + "old()\n")
            (root / "fresh.py").write_text("new()\n")
            (root / "other.py").write_text("# CI-MARK no-new-use other size=S to=new sym=Old -- avoid\n")
            (root / "nested").mkdir()
            (root / "nested/legacy.py").write_text("old()\n")
            (root / "ci-marks.toml").write_text(
                '[[mark]]\nkind="remove"\nid="legacy"\nsize="M"\nto="replacement.py"\n'
                'paths=["nested/**/*.py"]\n')
            subprocess.run(["git", "add", "."], cwd=root, env=env, check=True)
            subprocess.run(["git", "-c", "user.name=CI fixture", "-c",
                            "user.email=ci@invalid", "-c", "commit.gpgsign=false",
                            "commit", "-qm", "base"], cwd=root, env=env, check=True)
            for cwd, path, expected in [
                (root, "old.py", "new.py"),
                (root / "nested", "../old.py", "new.py"),
                (root, str(root / "nested/legacy.py"), "replacement.py"),
                (root, "nested/new.py", "replacement.py"),
                (root, "fresh.py", ""),
                (root, "other.py", ""),
                (root, "../outside.py", ""),
            ]:
                with self.subTest(path=path):
                    result = subprocess.run([sys.executable, ci.__file__, "touch", path],
                                            cwd=cwd, env=env, capture_output=True, text=True)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(result.stderr, "")
                    if expected:
                        self.assertIn(expected, result.stdout)
                        self.assertEqual(len(result.stdout.splitlines()), 1)
                    else:
                        self.assertEqual(result.stdout, "")

            batch = subprocess.run(
                [sys.executable, ci.__file__, "touch", "--",
                 "old.py", "fresh.py", "nested/new.py", "./old.py"],
                cwd=root, env=env, capture_output=True, text=True, check=True,
            )
            self.assertEqual(batch.stderr, "")
            self.assertEqual(batch.stdout.splitlines(), [
                "CI mark old: old.py is marked frozen; new work goes to new.py.",
                "CI mark legacy: nested/new.py is marked remove; new work goes to replacement.py.",
            ])

            brief = subprocess.run(
                [sys.executable, ci.__file__, "list", "--brief", "--",
                 "old.py", "other.py", "nested", "fresh.py", "../outside.py"],
                cwd=root, env=env, capture_output=True, text=True, check=True,
            )
            self.assertEqual(brief.stderr, "")
            self.assertEqual(set(brief.stdout.splitlines()), {
                "CI mark old: old.py is marked frozen; new work goes to new.py.",
                "CI mark other: other.py is marked no-new-use; new work goes to new.",
                "CI mark legacy: nested/legacy.py is marked remove; new work goes to replacement.py.",
            })

    def test_parse_line_and_validate(self):
        mark = ci.parse_line('//! CI-MARK frozen old size=S to="new API" -- fake=key -- rest', "x.rs", 7)
        self.assertEqual((mark.kind, mark.ident, mark.path, mark.line), ("frozen", "old", "x.rs", 7))
        self.assertEqual(mark.keys, {"size": "S", "to": "new API"})
        self.assertEqual(mark.text, "fake=key -- rest")
        self.assertIsNone(ci.parse_line('text = "CI-MARK frozen old"'))
        for source, problem in [
            ("# CI-MARK unknown old size=S to=new -- text", "unknown kind"),
            ("# CI-MARK frozen old_ size=S to=new -- text", "kebab-case"),
            ("# CI-MARK frozen old to=new unfamiliar=y -- text", "unknown key"),
            ("# CI-MARK frozen old size=S -- text", "missing replacement"),
            ("# CI-MARK remove old size=S to=new by=2027-02-29 -- text", "by must"),
            ("# CI-MARK frozen old size=S to=new moved=-1 -- text", "moved must"),
            ("# CI-MARK frozen old size=S to=new size=M", "repeated key"),
            ("# CI-MARK no-new-use old size=S to=new -- text", "needs sym or count"),
            ("# CI-MARK frozen old size=S to='new -- text", "quotation"),
        ]:
            with self.subTest(source=source):
                self.assertIn(problem, "; ".join(ci.problems_of(ci.parse_line(source), Counter())))
        self.assertEqual(ci.problems_of(mark, Counter()), [])

    def test_manifest_full_toml_and_globs(self):
        marks, reject = ci.parse_manifest('[pr]\nreject_default_off = true\n' + COUNTED.replace(
            'app/**/*.py"]', 'app/**/*.py",\n "some#path.py"] # comment'))
        self.assertTrue(reject)
        self.assertEqual(marks[0].line, 3)
        for path, match in [("app/code.py", True), ("app/dir/code.py", True),
                            ("app/code.rs", False), ("other/app/code.py", False), ("some#path.py", True)]:
            self.assertEqual(ci.scope_of(marks[0], path), match)
        self.assertTrue(ci.glob_matches("dir/sub/x.rs", "dir"))
        self.assertFalse(ci.glob_matches("dir/sub/x.rs", "dir/*.rs"))
        self.assertIn("invalid count regex", str(ci.problems_of(
            ci.parse_manifest(COUNTED.replace(r"Old\(", "("))[0][0], Counter())))
        with self.assertRaises(ValueError):
            ci.parse_manifest("[[mark]\n")

        bad_tree = {"ci-marks.toml": COUNTED.replace('size = "M"', "size = 2027-01-01")}
        bad_marks, _ = ci.collect_marks(bad_tree)
        report = ci.scan_report("", "", bad_tree, bad_marks, dt.date(2027, 1, 1))
        self.assertEqual(json.loads(json.dumps(report))["marks"][0]["state"], "malformed")

    def test_collect_block_and_carrier(self):
        path = "catalog/flat_rows_retired.rs"
        carrier = """    Retired {
        names: &[
           "a_tool", "b_tool",
        ],
        replaced_by: "new_tool with a key",
        remove_after: "2027-01-03",
    },
"""
        marks, _ = ci.collect_marks({
            "old.py": FROZEN + "x\n# CI-MARK-END old\ny\n",
            path: carrier,
            "example.md": "```python\n" + FROZEN + "```\n",
            "legacy.rs": "// REMOVE_AFTER(2027-01-03): text\n",
        })
        self.assertEqual(len(marks), 3)
        first = marks[0]
        self.assertFalse(ci.scope_of(first, "old.py", 1))
        self.assertTrue(ci.scope_of(first, "old.py", 2))
        self.assertFalse(ci.scope_of(first, "old.py", 3))
        retired = ci.carrier_marks(path, carrier)
        self.assertEqual([m.ident for m in retired],
                         ["catalog-flat-rows-retired-rs-a-tool", "catalog-flat-rows-retired-rs-b-tool"])
        self.assertEqual((retired[0].kind, retired[0].keys, retired[0].line),
                         ("remove", {"size": "S", "to": "new_tool with a key", "by": "2027-01-03"}, 1))
        self.assertRule("R5", {path: carrier}, {path: carrier.replace('remove_after:', 'not_a_date:')})

    def test_report_and_person_list(self):
        day = dt.date(2026, 12, 31)
        tree = {"ci-marks.toml": COUNTED, "app/code.py": "Old(Old())\nnew()\n",
                "retired.py": FROZEN.replace("frozen", "remove").replace(" --", " by=2026-01-03 --") + "x\n",
                "bad.py": "# CI-MARK broken bad -- text\n",
                "api.py": "# CI-MARK no-new-use api size=S to=New sym=Foo,Bar -- text\nFoo()\n",
                "caller.py": "Foo(Bar())\nFoo_ext()\n"}
        marks, _ = ci.collect_marks(tree)
        report = ci.scan_report("agent-herder", "abc", tree, marks, day)
        self.assertEqual(json.loads(json.dumps(report)), report)
        rows = {row["id"]: row for row in report["marks"]}
        self.assertEqual(rows["counted"]["scope_lines"], 2)
        self.assertEqual(rows["counted"]["count"], 1)
        self.assertFalse(rows["counted"]["when_true"])
        self.assertEqual(rows["api"]["uses_left"], 1)
        self.assertEqual(rows["old"]["state"], "overdue")
        self.assertEqual(rows["bad"]["state"], "malformed")
        self.assertTrue(rows["bad"]["problems"])
        self.assertEqual(report["future_tests"], {})
        self.assertEqual(ci.count_matches(marks[0], "Old(Old())\nOld()\n"), 2)
        self.assertEqual(ci.count_matches(marks[0], ""), 0)
        self.assertTrue(ci.scan_report("", "", {}, marks, day)["marks"][0]["when_true"])
        self.assertEqual(ci.state_of(ci.parse_line(FROZEN.replace(" --", " by=2027-01-14 --")), day, []), "soon")
        self.assertEqual(ci.state_of(ci.parse_line(FROZEN.replace(" --", " by=2027-01-15 --")), day, []), "open")
        self.assertEqual(len(ci.list_lines(report, marks, "app/code.py")), 1)
        self.assertIn("new work goes to New", ci.list_lines(report, marks, "app")[0])
        self.assertEqual(ci.list_lines(report, marks, "unrelated"), [])

    def test_r1_frozen_file_and_block(self):
        base = {"old.py": FROZEN + "x\nx\ny\n"}
        self.assertIn("new.py", self.assertRule("R1", base, {"old.py": base["old.py"] + "added\n"}))
        self.assertRule("R1", base, {"old.py": base["old.py"] + "\n"})
        self.assertEqual(ci.pr_findings(base, {"old.py": FROZEN + "x\ny\n"}), ([], []))
        block = {"old.py": FROZEN + "x\n# CI-MARK-END old\noutside\n"}
        before_end = block["old.py"].replace("# CI-MARK-END", "addition\n# CI-MARK-END")
        self.assertRule("R1", block, {"old.py": before_end})
        self.assertEqual(ci.pr_findings(block, {"old.py": block["old.py"] + "addition\n"}), ([], []))
        self.assertEqual(ci.line_edits({"f": "x\ny\nx\n"}, {"f": "x\nx\n"}, {"f"}),
                         [ci.Edit("f", 1, 1, ("y",), ())])

    def test_r2_symbols_and_count_ratchet(self):
        mark = "# CI-MARK no-new-use old size=S to=new sym=Foo,FooBar -- use new\n"
        base = {"old.py": mark + "Foo()\n"}
        self.assertTrue(ci.symbol_pattern(ci.parse_line(mark)).search("Foo()"))
        self.assertEqual(ci.pr_findings(base, {**base, "fn.py": "Foo_extra()\n"}), ([], []))
        self.assertEqual(ci.pr_findings(base, {"old.py": base["old.py"] + "Foo()\n"}), ([], []))
        self.assertRule("R2", base, {**base, "fn.py": "FooBar()\n"})
        base = {"ci-marks.toml": COUNTED, "app/one.py": "Old(1)\nOld(2)\n"}
        self.assertRule("R2", base, {**base, "app/one.py": "Old(9)\n"})
        self.assertRule("R2", base, {**base, "app/one.py": "Old(1)\nOld(1)\nOld(2)\n"})
        self.assertEqual(ci.pr_findings(base, {**base, "app/one.py": "Old(1)\n", "app/deep/file.py": "  Old(2)\n"}),
                         ([], []))
        self.assertEqual(ci.pr_findings(base, {**base, "app/one.py": "Old(2)\n", "other.py": "Old(3)\n"}), ([], []))

    def test_r3_work_must_go_with_file_block_paths_or_counted_mark(self):
        base = {"old.py": FROZEN + "x\ny\n"}
        self.assertRule("R3", base, {"old.py": "y\n"})
        self.assertEqual(ci.pr_findings(base, {}), ([], []))
        base = {"old.py": FROZEN + "x\ny\n# CI-MARK-END old\noutside\n"}
        self.assertRule("R3", base, {"old.py": "y\noutside\n"})
        self.assertEqual(ci.pr_findings(base, {"old.py": "outside\n"}), ([], []))
        base = {"ci-marks.toml": COUNTED, "app/code.py": "Old()\nnew()\n"}
        self.assertRule("R3", base, {"app/code.py": "Old()\nnew()\n"})
        self.assertEqual(ci.pr_findings(base, {"app/code.py": "new()\n"}), ([], []))
        manifest = '[[mark]]\nkind="frozen"\nid="image"\nsize="S"\nto="new"\npaths=["img"]\n'
        self.assertRule("R3", {**base, "ci-marks.toml": manifest, "img": None}, {"img": None})

    def test_named_done_test_is_linted_and_enabled_without_running_it(self):
        mark = "# CI-MARK change old size=S done=test:module::test_new -- migrate it\n"
        declared = ci.parse_line(mark)
        path = "tests/example.rs"
        active = "#[test]\nfn test_new() {}\n"
        skipped = active.replace("fn", '#[ignore = "CI-MARK old"]\nfn')
        self.assertEqual(ci.test_status(declared, {path: skipped}), "disabled")
        self.assertEqual(ci.test_status(declared, {path: active}), "enabled")
        self.assertEqual(ci.test_status(declared, {path: "fn test_new() {}\n"}), "missing")
        self.assertEqual(ci.test_status(declared, {"t.py":
            '@pytest.mark.skip(reason="CI-MARK old")\ndef test_new(): pass\n'}), "disabled")
        self.assertEqual(ci.test_status(declared, {"t_test.go":
            'func test_new(t *testing.T) { t.Skip("CI-MARK old") }\n'}), "disabled")
        self.assertEqual(ci.test_status(declared, {"t.test.ts":
            'test.skip("test_new CI-MARK old", () => {});\n'}), "disabled")
        self.assertEqual(ci.test_status(declared, {"t.test.ts": 'test("test_new", () => {});\n'}), "enabled")
        self.assertIn("named test", self.assertRule("R5", {}, {"old.py": mark}))
        base = {"old.py": mark, path: skipped}
        self.assertEqual(ci.pr_findings({}, base), ([], []))
        self.assertRule("R3", base, {path: skipped})
        self.assertRule("R3", base, {})
        self.assertRule("R3", {"old.py": mark, path: active}, {path: active})
        self.assertEqual(ci.pr_findings(base, {path: active}), ([], []))

    def test_r4_later_needs_number_and_reason_not_earlier(self):
        old = FROZEN.replace(" --", " by=2027-03-01 --")
        base = {"old.py": old + "x\n"}
        later = old.replace("2027-03-01", "2027-04-01")
        self.assertTrue(ci.moved_later(ci.parse_line(old), ci.parse_line(later)))
        self.assertRule("R4", base, {"old.py": later + "x\n"})
        bumped = later.replace(" --", " moved=1 --")
        self.assertRule("R4", base, {"old.py": bumped + "x\n"})
        self.assertEqual(ci.pr_findings(base, {"old.py": bumped.replace("retire old code", "upstream moved cutover") + "x\n"}),
                         ([], []))
        self.assertEqual(ci.pr_findings(base, {"old.py": old.replace("2027-03-01", "2027-02-01") + "x\n"}), ([], []))
        self.assertFalse(ci.moved_later(ci.parse_line(old.replace("2027-03-01", "version:1.10.0")),
                                        ci.parse_line(old.replace("2027-03-01", "version:1.2.0"))))

    def test_r5_only_changed_marks_and_exceptions(self):
        old = {"old.py": FROZEN + "code\n"}
        head = {"old.py": FROZEN + "code\nnew\n"}
        self.assertRule("R1", old, head, "CI-Mark-Exempt: old \n")
        self.assertRule("R1", old, head, "Body mentions CI-Mark-Exempt: old reason\n")
        self.assertEqual(ci.exemptions_of("CI-Mark-Exempt: old hotfix\r\n"), {"old": "hotfix"})
        self.assertEqual(ci.pr_findings(old, head, "CI-Mark-Exempt: old hotfix"), ([], ["old"]))
        self.assertRule("R5", old, {**old, "other.py": FROZEN}, "CI-Mark-Exempt: old hotfix")
        invalid = {"bad.py": "# CI-MARK unknown bad -- text\n"}
        self.assertEqual(ci.pr_findings(invalid, {**invalid, "ok.py": "unrelated\n"}), ([], []))
        self.assertRule("R5", invalid, {"bad.py": "# CI-MARK unknown bad -- other text\n"})

    def test_joined_receipt(self):
        base, head = "0" * 40, "1" * 40
        self.assertEqual(ci.joined_batch("Herder integration CI v1\n" + json.dumps(
            {"base": base, "group": [[123, head]]})), (base, [(123, head)]))
        with self.assertRaises(ValueError):
            ci.joined_batch("conventional commit")
        with self.assertRaises(ValueError):
            ci.joined_batch("Herder integration CI v1\n" + json.dumps(
                {"base": base, "group": [[False, head]]}))

    def test_default_off_check_from_pr_2127(self):
        self.assertEqual(ci.switch('flag.Bool("feature_a", false, "example")'), ("feature_a", True))
        self.assertIsNone(ci.switch("something = false"))
        self.assertTrue(ci.settings_path(".env"))
        self.assertFalse(ci.settings_path("tests/sample.rs"))
        self.assertEqual(ci.disabled_switches([ci.Edit("a.rs", 0, 0,
            ("feature_old: bool = true;",), ("feature_old: bool = false;",))]), [])
        base = {"ci-marks.toml": "[pr]\nreject_default_off = true\n"}
        self.assertIn("ship it on or remove it", ci.pr_findings(base, {**base, "a.rs": "const feature_a: bool = false;\n"})[0][0])
        self.assertEqual(ci.pr_findings({}, {"a.rs": "const feature_a: bool = false;\n"}), ([], []))



class GitTest(unittest.TestCase):
    def test_five_pull_request_diffs_and_cli(self):
        env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            def git(*args):
                return subprocess.check_output(["git", *args], cwd=root, env=env, text=True, stderr=subprocess.PIPE).strip()

            def write(path, content):
                target = root / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(content, encoding="utf-8")

            def commit():
                git("add", ".")
                git("-c", "user.name=ci-marks fixture", "-c", "user.email=ci-marks@invalid",
                    "-c", "commit.gpgsign=false", "commit", "-m", "fixture")
                return git("rev-parse", "HEAD")

            def run(*args):
                return subprocess.run([sys.executable, ci.__file__, *args], cwd=root, env=env,
                                      capture_output=True, text=True, check=False)

            action_path = Path(ci.__file__).resolve().parents[1] / ".github/actions/ci-marks"
            action_script = textwrap.dedent((action_path / "action.yml").read_text().split("      run: |\n", 1)[1])
            git("init", "-q")
            runner = root / ".git" / "bin"
            runner.mkdir()
            (runner / "python3").symlink_to(sys.executable)

            def run_action(base, head, provider=action_path):
                action_env = {**env, "PATH": str(runner) + os.pathsep + env["PATH"],
                              "GITHUB_ACTION_PATH": str(provider), "CI_MARK_BASE": base,
                              "CI_MARK_HEAD": head, "CI_MARK_PR_TEXT": "", "CI_MARK_JOINED": "false"}
                return subprocess.run(["bash", "-e", "-o", "pipefail", "-c", action_script], cwd=root,
                                      env=action_env, capture_output=True, text=True, check=False)

            write("frozen file.py", FROZEN + "a\nb\n")
            write("dated.py", "# CI-MARK remove dated size=S to=replacement by=2000-01-01 -- old\ncode\n")
            write("ci-marks.toml", COUNTED)
            write("app/code.py", "Old(1)\n")
            base = commit()
            write("base-only.py", "unmerged change on the base branch\n")
            advanced_base = commit()
            for title, path, text, expected, message in [
                ("frozen addition", "frozen file.py", FROZEN + "a\nb\nadded\n", 1, "new.py"),
                ("frozen deletion", "frozen file.py", FROZEN + "a\n", 0, ""),
                ("count increases", "app/code.py", "Old(1)\nOld(2)\n", 1, "New"),
                ("mark removal", "frozen file.py", "a\nb\n", 1, "code remains"),
                ("unrelated with overdue mark", "unrelated.py", "unrelated content\n", 0, ""),
            ]:
                with self.subTest(title=title):
                    git("reset", "--hard", base)
                    write(path, text)
                    head = commit()
                    result = run("pr", advanced_base, f"--head={head}")
                    self.assertEqual(result.returncode, expected, (result.stdout, result.stderr))
                    self.assertIn(message, result.stdout)
                    self.assertEqual(result.stderr, "")
            write("dated.py", "dirty working tree is not scanned\n")
            result = run("scan", "--json")
            self.assertEqual(result.stderr, "")
            report = json.loads(result.stdout)
            self.assertEqual(report["commit"], git("rev-parse", "HEAD"))
            self.assertEqual(next(row["state"] for row in report["marks"] if row["id"] == "dated"), "overdue")
            self.assertIn("new.py", run("list", "frozen file.py").stdout)
            result = run("pr", "does-not-exist")
            self.assertEqual(result.returncode, 0)
            self.assertIn("warning: CI marks were not checked", result.stderr)
            write("ci-marks.toml", "[[mark]\n")
            commit()
            result = run("pr", base)
            self.assertEqual(result.returncode, 0)
            self.assertIn("warning: CI marks were not checked", result.stderr)


    def test_joined_prs_use_only_their_own_exemption_lines(self):
        env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            def git(*args):
                return subprocess.check_output(["git", "-c", "user.name=CI fixture",
                    "-c", "user.email=ci@invalid", "-c", "commit.gpgsign=false", *args],
                    cwd=root, env=env, text=True, stderr=subprocess.PIPE).strip()

            git("init", "-q")
            (root / "frozen.py").write_text(FROZEN + "old()\n")
            (root / "ci-marks.toml").write_text(COUNTED)
            git("add", ".")
            git("commit", "-m", "base")
            base = git("rev-parse", "HEAD")
            members = []
            for number, path, text in [
                (12, "frozen.py", FROZEN + "old()\nrepair()\n"),
                (13, "app/legacy.py", "Old(2)\n"),
            ]:
                git("checkout", "--detach", base)
                target = root / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(text)
                git("add", ".")
                git("commit", "-m", f"PR #{number}")
                members.append([number, git("rev-parse", "HEAD")])
            git("checkout", "--detach", base)
            for number, sha in members:
                git("merge", "--no-ff", "-m", f"Join #{number}", sha)
            git("commit", "--allow-empty", "-m", "Herder integration CI v1\n"
                + json.dumps({"base": base, "group": members}))

            mock_gh = root / ".git" / "gh"
            env["PATH"] = str(mock_gh.parent) + os.pathsep + env["PATH"]
            for covered in (False, True):
                first = json.dumps({"head": {"sha": members[0][1]},
                                    "body": "CI-Mark-Exempt: old hotfix\nCI-Mark-Exempt: counted not my PR"})
                second = json.dumps({"head": {"sha": members[1][1]},
                                     "body": "CI-Mark-Exempt: counted real emergency" if covered else ""})
                mock_gh.write_text(f"""#!/bin/sh
case "$2" in
  */12) printf '%s\\n' '{first}' ;;
  */13) printf '%s\\n' '{second}' ;;
  *) exit 2 ;;
esac
""")
                mock_gh.chmod(0o700)
                result = subprocess.run([sys.executable, ci.__file__, "pr", "--joined-repo=example/repo"],
                                        cwd=root, env=env, capture_output=True, text=True)
                self.assertEqual(result.returncode, 0 if covered else 1, (result.stdout, result.stderr))
                self.assertEqual(result.stderr, "")
                self.assertIn("PR #12: CI-MARK old: PR exemption used", result.stdout)
                if covered:
                    self.assertIn("PR #13: CI-MARK counted: PR exemption used", result.stdout)
                else:
                    self.assertIn("PR #13: app/legacy.py adds a line that matches the marked count", result.stdout)


def test_ci_marks_workflow_preserves_standing_integration():
    """The joined-tree PR guard must cover every member, not only HEAD~1."""
    root = Path(__file__).resolve().parents[2]
    workflow = (root / ".github/workflows/arch-guard.yml").read_text()
    assert "  workflow_call:" in workflow
    assert "closed]" in workflow and "github.event.action != 'closed'" in workflow
    assert "vars.INTEGRATION_CI == 'off'" in workflow
    assert "cancel-in-progress: true" in workflow
    assert workflow.count("uses: ./.github/actions/ci-marks") == 1
    assert "base: ${{ github.event.pull_request.base.sha || 'origin/main' }}" in workflow
    for native_test in (
        "test_ci_marks.py", "test_check_replaced_code.py", "test_session_copy.py",
        "test_pr_concurrency.py", "test_standing_integration.py", "test_ci_docs_only.py",
        "test_full_build_once.py", "test_called_workflow_permissions.py", "test_tested_tree.py", "test_traz.py",
    ):
        assert f"tests/native/{native_test}" in workflow
    for old in ("expired-ok", "check_remove_after.py", "uses: ./.github/actions/replaced-code-check"):
        assert old not in workflow
    # The release-only version check is migrated in ci-marks-future, not this PR.
    release = (root / ".github/workflows/release.yml").read_text()
    assert "scripts/check_replaced_code.py --expiry-only" in release


if __name__ == "__main__":
    unittest.main()
