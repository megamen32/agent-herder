"""Exercise the actual queue against a disposable Git remote and synthetic GitHub receipts."""
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
REPO = "megamen32/agent-herder"
GH = """#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
from urllib.parse import parse_qs, urlsplit
args = sys.argv[1:]
route = next(value for value in args if value.startswith("repos/"))
fixture = Path(os.environ["QUEUE_FIXTURE"])
if "/runs?" in route:
    query = parse_qs(urlsplit(route).query)
    sha, branch = query["head_sha"][0], query["branch"][0]
    state = json.loads((fixture / "runs.json").read_text()).get(f"{branch}:{sha}")
    runs = [] if not state else [{"head_branch":branch, "head_sha":sha, "event":"push",
        "status":"completed", "conclusion":state, "head_repository":{"full_name":"megamen32/agent-herder"},
        "html_url":"https://example.test/run"}]
    print(json.dumps({"workflow_runs":runs}))
elif "--method" in args:
    record = fixture / "promotion.json"
    print(f"[{record.read_text()}]" if record.exists() else "[]")
else:
    body = next(value[5:] for value in args if value.startswith("body="))
    (fixture / "promotion.json").write_text(json.dumps({"number":99, "title":"Promote integration",
        "body":body, "draft":False,"labels":[]}))
"""


class StandingIntegration(unittest.TestCase):
    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.checkout, env=self.env, text=True).strip()

    def queue(self, *heads):
        r = subprocess.run(["bash", ROOT / "scripts/standing-integration.sh", REPO, *heads],
                           env=self.env, text=True, capture_output=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        return json.loads(r.stdout)

    def remote(self, branch):
        return self.git("ls-remote", "origin", f"refs/heads/{branch}").split()[0]

    def test_two_members_one_full_check_and_no_promotion_of_an_old_or_cancelled_head(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            remote = root / "remote"
            self.checkout = root / "checkout"
            self.checkout.mkdir()
            gh = root / "gh"
            gh.write_text(GH)
            gh.chmod(0o755)
            self.env = dict(os.environ, QUEUE_FIXTURE=d, PATH=f"{d}:{os.environ['PATH']}",
                            GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_COUNT="1",
                            GIT_CONFIG_KEY_0=f"url.{remote}.insteadOf",
                            GIT_CONFIG_VALUE_0=f"https://github.com/{REPO}.git")
            runs = root / "runs.json"
            runs.write_text("{}")
            self.git("init", "--bare", str(remote))
            self.git("init", "-b", "main")
            self.git("config", "user.email", "test@example.test")
            self.git("config", "user.name", "Integration test")
            ledger = self.checkout / "crates/herder/workflows/history.sha256"
            ledger.parent.mkdir(parents=True)
            (ledger.parent / "recipe.ts").write_text("exit;\n")
            ledger.write_text("# Initial ledger\n")
            self.git("add", ".")
            self.git("commit", "-m", "Base")
            original = self.git("rev-parse", "HEAD")
            self.git("remote", "add", "origin", str(remote))
            self.git("push", "origin", "main")
            heads = []
            for n in (1, 2):
                self.git("checkout", "--detach", original)
                (self.checkout / f"source{n}").write_text(str(n))
                ledger.write_text(f"# Initial ledger\nunused-{n}\n")
                self.git("add", ".")
                self.git("commit", "-m", f"PR #{n}")
                heads.append(self.git("rev-parse", "HEAD"))
                self.git("push", "origin", f"HEAD:refs/pull/{n}/head")
            staged = self.queue(*(f"{n}:{head}" for n, head in enumerate(heads, 1)))
            self.assertIn("staged", staged["notes"][0])
            self.assertEqual(staged["conflicts"], [])
            candidate = self.remote("integration-preflight")
            self.assertEqual(self.git("ls-remote", "origin", "refs/heads/integration"), "")
            self.queue()
            self.assertEqual(self.remote("main"), original)
            runs.write_text(json.dumps({f"integration-preflight:{candidate}": "success"}))
            self.queue()
            self.assertEqual(self.remote("integration"), candidate)
            self.assertIn("Joins: #1, #2", (root / "promotion.json").read_text())
            self.git("fetch", "origin", "integration")
            joined = self.git("show", f"{candidate}:crates/herder/workflows/history.sha256")
            self.assertIn("unused-1", joined)
            self.assertIn("unused-2", joined)
            self.assertRegex(joined, r"(?m)^[0-9a-f]{64} recipe$")
            self.assertEqual(self.remote("main"), original)

            runs.write_text(json.dumps({f"integration:{candidate}": "cancelled",
                                        f"integration:{original}": "success"}))
            self.queue()
            self.assertEqual(self.remote("main"), original)
            runs.write_text(json.dumps({f"integration:{candidate}": "success"}))
            self.queue()
            landed = self.remote("main")
            self.git("fetch", "origin", "main")
            self.assertEqual(self.git("show", "-s", "--format=%P", landed), f"{original} {candidate}")
            self.assertEqual(self.git("rev-parse", f"{candidate}^{{tree}}"),
                             self.git("rev-parse", f"{landed}^{{tree}}"))
            for head in heads:
                self.git("merge-base", "--is-ancestor", head, landed)
            self.queue()
            self.assertEqual(landed, self.remote("main"))
            self.assertEqual(self.git("ls-remote", "origin", "refs/heads/merge-batch/*"), "")

    def test_receipt_requires_same_tree_run_and_commit(self):
        spec = importlib.util.spec_from_file_location("receipt", ROOT / "scripts/tested-integration.py")
        receipt = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(receipt)
        run = dict(head_sha="candidate", head_branch="integration", event="push",
                   status="completed", conclusion="success", head_repository={"full_name": REPO})
        parents = ["base", "candidate"]
        self.assertTrue(receipt.passed(parents, "tree", "tree", run, REPO))
        self.assertFalse(receipt.passed(parents, "tree", "other", run, REPO))
        for key, value in (("conclusion", "cancelled"), ("head_sha", "older"),
                           ("head_branch", "main"), ("event", "pull_request"),
                           ("status", "in_progress"), ("head_repository", {"full_name":"fork/agent-herder"})):
            with self.subTest(key=key):
                self.assertFalse(receipt.passed(parents, "tree", "tree", dict(run, **{key: value}), REPO))
