"""One fake GitHub for the CI dispatcher; never touches a real repository."""
import importlib.util
from pathlib import Path
import re
import tempfile
import unittest
from unittest.mock import Mock, patch

spec = importlib.util.spec_from_file_location(
    "standing_integration", Path(__file__).parents[2] / "scripts/standing-integration.py")
queue = importlib.util.module_from_spec(spec)
spec.loader.exec_module(queue)


class FakeGitHub:
    def __init__(self):
        self.base = "base"
        self.tip = ""
        self.manifest = None
        self.run = None
        self.published = []
        self.statuses = {}
        self.merges = []
        self.conflicts = set()
        self.tip_age = 0

    def age(self, _tip):
        return self.tip_age

    def snapshot(self):
        return self.base, self.tip, self.manifest

    def receipt(self, _tip):
        return self.run

    def certified(self, member, base):
        return self.statuses.get(tuple(member)) == ('success', 'Passed on ' + base)

    def eligible(self, _members):
        return True

    def status(self, member, state, why, url=""):
        self.statuses[tuple(member)] = state, why
        return True

    def publish(self, base, tip, group, rest, probe=None, urgent=False, failure_url=None):
        assert base == self.base and tip == self.tip
        assert self.run is None or self.run["status"] == "completed"
        group = [p for p in group if tuple(p) not in self.conflicts
                 or not self.status(p, "failure", "Conflict in joined tree")]
        if not group and not probe:
            return False
        self.tip = f"integration-{len(self.published) + 1}"
        self.manifest = dict(base=base, group=group, rest=rest, probe=probe, urgent=urgent, failure_url=failure_url)
        self.published.append(self.manifest)
        self.run = None  # The ref is already reserved while GitHub indexes its push.
        return True

    def finish(self, conclusion):
        self.run = dict(status="completed", conclusion=conclusion, html_url="fake-run")

    def promote(self, base, tip):
        assert base == self.base and tip == self.tip
        self.merges.append(self.manifest["group"])
        self.base = tip
        return True


def pulls(n):
    return [[i, f"head-{i}"] for i in range(1, n + 1)]


class EligibilityDecisionTest(unittest.TestCase):
    def test_pure_batch_admission_cases(self):
        member = (7, "a" * 40)
        base = {"state": "open", "draft": False, "title": "Ready", "labels": [],
                "body": "", "base": {"ref": "main"},
                "head": {"sha": member[1], "repo": {"full_name": "acme/demo"}}}
        cases = (
            ("eligible", {}, True),
            ("closed", {"state": "closed"}, False),
            ("draft", {"draft": True}, False),
            ("changed head", {"head": {"sha": "b" * 40,
                                      "repo": {"full_name": "acme/demo"}}}, False),
            ("foreign repository", {"head": {"sha": member[1],
                                               "repo": {"full_name": "other/repo"}}}, False),
            ("wrong base", {"base": {"ref": "release"}}, False),
            ("hold label", {"labels": [{"name": "hold"}]}, False),
            ("do not merge body", {"body": "Do not merge yet"}, False),
        )
        for name, changes, expected in cases:
            with self.subTest(name=name):
                pr = {**base, **changes}
                self.assertEqual(queue.eligible([member], [pr], "acme/demo"), expected)
        self.assertFalse(queue.eligible([member], [], "acme/demo"))


class StandingIntegrationTest(unittest.TestCase):
    def tick(self, gh, members, urgent=(), mode="merge"):
        admitted = [p for p in members if gh.statuses.get(tuple(p), ("",))[0] != "failure"]
        queue.tick(gh, mode, admitted, list(urgent))

    def test_40_pushes_wait_in_prs_and_become_one_next_run(self):
        gh = FakeGitHub()
        self.tick(gh, pulls(1))  # Earlier work owns the lane.
        self.tick(gh, pulls(41))  # Push indexed late: still no duplicate.
        self.assertEqual(len(gh.published), 1)
        gh.run = {"status": "in_progress"}
        for n in range(2, 42):  # Forty pushes inside a minute, arbitrary dispatcher ticks.
            self.tick(gh, pulls(n))
            self.assertEqual(len(gh.published), 1)
        gh.finish("success")
        self.tick(gh, pulls(41))
        self.assertEqual(gh.published[1]["group"], pulls(41)[1:])
        self.assertEqual(len(gh.published), 2)
        self.tick(gh, pulls(41)[1:])
        self.assertEqual(len(gh.published), 2)
        gh.run = {"status": "queued"}
        self.tick(gh, pulls(42)[1:])
        self.assertEqual(len(gh.published), 2)

    def test_bisects_red_member_after_clean_base_and_lands_good_siblings(self):
        gh = FakeGitHub()
        members = pulls(5)
        gh.conflicts.add(tuple(members[4]))
        self.tick(gh, members)
        for _ in range(12):
            if gh.run is None:
                gh.finish("failure" if members[1] in gh.manifest["group"] else "success")
            remaining = [p for p in members if not any(p in merged for merged in gh.merges)]
            self.tick(gh, remaining)
        self.assertEqual(sorted(p[0] for group in gh.merges for p in group), [1, 3, 4])
        self.assertEqual(gh.statuses[tuple(members[1])][0], "failure")
        self.assertEqual(gh.statuses[tuple(members[4])][1], "Conflict in joined tree")
        self.assertTrue(any(batch["probe"] == members[1] for batch in gh.published))

    def test_urgent_is_one_next_batch_and_check_only_does_not_merge(self):
        gh = FakeGitHub()
        self.tick(gh, pulls(1), mode="check")
        gh.finish("success")
        self.tick(gh, pulls(4), urgent=pulls(4)[2:3], mode="check")
        self.assertEqual(gh.manifest["group"], pulls(4)[2:3])
        gh.finish("success")
        # No retry of the same urgent SHA, nor of the already certified checked head alone.
        self.tick(gh, pulls(4), urgent=pulls(4)[2:3], mode="check")
        self.assertEqual(gh.manifest["group"], [pulls(4)[1], pulls(4)[3]])
        self.assertEqual(gh.merges, [])

    def test_changed_member_cannot_certify_or_merge_old_batch(self):
        gh = FakeGitHub()
        self.tick(gh, pulls(2))
        gh.finish("success")
        updated = [pulls(2)[0], [2, "new-head"]]
        self.tick(gh, updated)
        self.assertEqual(gh.merges, [])
        self.assertEqual(gh.statuses, {})
        self.assertEqual(gh.manifest["group"], updated)

    def test_required_check_is_not_replaced_by_a_different_app(self):
        status = {"context": "integration / batch", "state": "success"}
        required = [("integration / batch", 42)]
        self.assertEqual(queue.missing_checks([("integration / batch", None)], [status], []), [])
        self.assertEqual(queue.missing_checks(required, [status], []), required)
        action = {"name": "integration / batch", "conclusion": "success", "app": {"id": 42}}
        self.assertEqual(queue.missing_checks(required, [status], [action]), [])

    def test_a_run_that_cannot_start_is_red_and_does_not_hold_the_queue(self):
        gh = FakeGitHub()
        members = pulls(2)
        self.tick(gh, members)
        for _ in range(8):
            if gh.run is None:
                gh.finish("startup_failure" if members[1] in gh.manifest["group"] else "success")
            self.tick(gh, [p for p in members if not any(p in merged for merged in gh.merges)])
        self.assertEqual([p[0] for group in gh.merges for p in group], [1])
        self.assertEqual(gh.statuses[tuple(members[1])][0], "failure")

    def test_a_red_batch_looks_at_the_not_checked_members_first(self):
        gh = FakeGitHub()
        members = pulls(4)
        self.tick(gh, members)
        gh.manifest["unchecked"] = [3, 4]
        gh.finish("failure")
        self.tick(gh, members)
        self.assertEqual(gh.manifest["group"], members[2:])

    def test_a_cancelled_run_is_left_behind_once_main_has_moved(self):
        gh = FakeGitHub()
        self.tick(gh, pulls(2))
        gh.finish("cancelled")
        self.tick(gh, pulls(2))  # Same main: somebody can still rerun it.
        self.assertEqual(len(gh.published), 1)
        gh.base = "fixed"
        self.tick(gh, pulls(2))
        self.assertEqual(gh.published[-1]["base"], "fixed")
        self.assertEqual(gh.published[-1]["group"], pulls(2))

    def test_only_a_run_without_a_verdict_on_an_unmoved_main_waits_for_a_rerun(self):
        for conclusion, base, waits in [("cancelled", "built-on", True), ("cancelled", "tip", True),
                                        ("cancelled", "moved", False), ("success", "built-on", False),
                                        ("failure", "built-on", False)]:
            with self.subTest(conclusion=conclusion, base=base):
                self.assertEqual(queue.awaits_rerun(conclusion, base, "built-on", "tip"), waits)

    def test_a_push_to_one_member_of_a_red_batch_does_not_rejoin_the_others_whole(self):
        gh = FakeGitHub()
        self.tick(gh, pulls(5))
        gh.finish("failure")
        pushed = [[1, "new-head"], *pulls(5)[1:]]
        self.tick(gh, pushed)
        self.assertEqual(gh.published[-1]["group"], pulls(5)[1:3])
        self.assertEqual(gh.published[-1]["rest"], [pulls(5)[3:]])

    def test_a_stale_batch_that_never_got_a_run_is_replaced(self):
        # A member renamed the workflow, so the dispatcher's run never existed and the member has since moved on.
        gh = FakeGitHub()
        self.tick(gh, pulls(3))
        pushed = [[1, "new-head"], *pulls(3)[1:]]
        self.tick(gh, pushed)  # Young: GitHub may still be indexing the push.
        gh.tip_age = 3600
        self.tick(gh, pulls(3))  # Nothing changed: wait, do not spin.
        self.assertEqual(len(gh.published), 1)
        self.tick(gh, pushed)
        self.assertEqual(gh.published[-1]["group"], pushed)

    def test_red_base_blames_no_pr(self):
        gh = FakeGitHub()
        self.tick(gh, pulls(1))
        gh.finish("failure")
        self.tick(gh, pulls(1))
        self.assertEqual(gh.manifest["group"], [])
        gh.finish("failure")
        self.tick(gh, pulls(1))
        self.assertEqual(len(gh.published), 2)
        self.assertEqual(gh.statuses, {})

    def test_connected_repo_defaults_on_and_unconnected_stays_legacy(self):
        def github(*args, **kwargs):
            path = args[-1]
            if "/actions/variables/" in path:
                raise queue.CommandError("gh api: Not Found (HTTP 404)")
            if "unconnected" in path:
                raise queue.CommandError("gh api: Not Found (HTTP 404)")
            self.assertTrue(path.endswith("/actions/workflows/integration-ci.yml"))
            return 0, '{"path":".github/workflows/integration-ci.yml","state":"active"}'
        with patch.object(queue, "command", side_effect=github):
            self.assertEqual(queue.queue_mode("megamen32/agent-herder"), "merge")
            self.assertEqual(queue.queue_mode("megamen32/universal-userio"), "merge")
            self.assertEqual(queue.queue_mode("megamen32/vpn-panel"), "merge")
            self.assertEqual(queue.queue_mode("megamen32/bezhands"), "check")
            self.assertEqual(queue.queue_mode("megamen32/unconnected"), "off")
        with patch.object(queue, "command", return_value=(0, '{"value":"off"}')):
            self.assertEqual(queue.queue_mode("megamen32/agent-herder"), "off")
        # A stale explicit merge variable cannot grant BezHands auto-merging.
        with patch.object(queue, "command", side_effect=[
                (0, '{"value":"merge"}'), (0, '{"state":"active"}')]):
            self.assertEqual(queue.queue_mode("megamen32/bezhands"), "check")

    def test_existing_integration_pull_prevents_ref_replacement_even_at_main(self):
        gh = object.__new__(queue.GitHub)
        gh.repo = "megamen32/agent-herder"
        gh.refs = Mock(return_value={"main": "same", "integration": "same"})
        gh.api = Mock(return_value=[{"number": 2182, "state": "open"}])
        gh.git = Mock()
        with self.assertRaisesRegex(queue.CommandError, "head of an open PR"):
            gh.snapshot()
        with self.assertRaisesRegex(queue.CommandError, "head of an open PR"):
            gh.push("next", "integration", "same")
        gh.refs.assert_not_called()
        gh.git.assert_not_called()

    def test_promote_accepts_a_git_fast_forward_only(self):
        with tempfile.TemporaryDirectory(prefix="standing-integration-test-") as cwd:
            gh = queue.GitHub("example/repo", cwd)
            gh.git("commit", "--allow-empty", "-m", "main")
            base = gh.git("rev-parse", "HEAD")[1]
            gh.git("commit", "--allow-empty", "-m", "integration")
            tip = gh.git("rev-parse", "HEAD")[1]
            gh.rules_allow_promotion = Mock(return_value=True)
            gh.push = Mock(return_value=True)
            with patch.object(queue, "queue_mode", return_value="merge"):
                self.assertTrue(gh.promote(base, tip))
                with self.assertRaisesRegex(queue.CommandError, "not a fast-forward"):
                    gh.promote(tip, base)
            gh.push.assert_called_once_with(tip, "main", base)

    def test_workflow_defines_required_job_for_cutover(self):
        # Actual branch rules read on 31.12: only agent-herder has a required
        # check, from the GitHub Actions app; the other three are unprotected.
        requirements = {"agent-herder":[("Browser fixture and ChatGPT recovery",15368)],
                        "universal-userio":[], "vpn-panel":[], "bezhands":[]}
        workflow = (Path(__file__).parents[2] / ".github/workflows/integration-ci.yml").read_text()
        # GitHub prefixes a reusable workflow's jobs with the caller name.
        # Only a job in this top-level workflow can emit the exact required name.
        names = re.findall(r"^    name: (.+)$", workflow, re.M)
        runs = [{"name":name, "conclusion":"success","app":{"id":15368}} for name in names]
        for repo, required in requirements.items():
            with self.subTest(repo=repo):
                self.assertEqual(queue.missing_checks(required, [], runs), [])
        self.assertIn("needs: fleet", workflow)
        self.assertIn("needs.fleet.result", workflow)

    def test_audit_reads_only_the_integration_run_check_suite(self):
        gh = object.__new__(queue.GitHub)
        gh.repo = "megamen32/agent-herder"
        name = "Browser fixture and ChatGPT recovery"
        gh.main_requirements = Mock(return_value=([(name, 15368)], True))
        run = dict(head_repository={"full_name": gh.repo}, check_suite_id=7, head_sha="tested",
                   html_url="integration-run", conclusion="success")
        workflow = "actions/workflows/integration-ci.yml/runs?branch=integration&event=push&status=completed&per_page=10"
        reported = {"name": "fleet / " + name, "app": {"id": 15368}, "conclusion": "success"}
        replies = {
            workflow: {"workflow_runs": [run]},
            "check-suites/7/check-runs?per_page=100": [{"check_runs": [reported]}],
            "commits/tested/status?per_page=100": {"statuses": []},
        }
        gh.api = Mock(side_effect=lambda path, *_: replies[path])
        self.assertEqual(gh.audit()["missing"], [(name, 15368)])
        reported["name"] = name
        self.assertEqual(gh.audit()["result"], "matched")
        replies[workflow]["workflow_runs"] = []
        self.assertEqual(gh.audit()["result"], "no completed integration push")


class FreshAdmissionTest(unittest.TestCase):
    """Exercise the real publisher, joining and compare-and-swap boundaries."""
    BASE, OLD, TIP, HEAD_A, HEAD_B = (c * 40 for c in "abcde")
    A, B = [1, HEAD_A], [2, HEAD_B]

    def publisher(self, observations):
        gh = object.__new__(queue.GitHub)
        gh.repo = "example/repo"
        gh.record_workflows = Mock()
        gh.refs = Mock(return_value={"integration": self.OLD})
        gh.status = Mock()
        published, manifests = [], []
        fetched = None

        def api(path, *args):
            if path.startswith("pulls?state=open"):
                return []
            number = int(path.split("/")[-1])
            states = observations[number]
            state = states.pop(0) if len(states) > 1 else states[0]
            if isinstance(state, Exception):
                raise state
            head = self.A[1] if number == 1 else self.B[1]
            return {"state": "open", "draft": False, "title": "fixture", "labels": [],
                    "body": "", "base": {"ref": "main"},
                    "head": {"sha": head, "repo": {"full_name": gh.repo}}, **state}

        def git(*args, **kwargs):
            nonlocal fetched
            if args[0] == "fetch":
                fetched = int(args[-1].split("/")[2])
            elif args == ("rev-parse", "FETCH_HEAD"):
                return 0, self.A[1] if fetched == 1 else self.B[1]
            elif args[0] == "merge-base":
                return 1, ""
            elif args[0] == "commit" and args[-1].startswith(queue.MARKER):
                manifests.append(args[-1])
            elif args == ("rev-parse", "HEAD"):
                return 0, self.TIP
            elif args == ("log", "-1", "--format=%B", self.TIP):
                return 0, manifests[-1]
            elif args[0] == "push":
                published.append(queue.json.loads(manifests[-1][len(queue.MARKER):]))
            return 0, ""

        gh.api = Mock(side_effect=api)
        gh.git = Mock(side_effect=git)
        return gh, published

    def test_draft_in_earlier_ready_snapshot_does_not_join_but_sibling_can(self):
        gh, published = self.publisher({1: [{"draft": True}], 2: [{}]})
        self.assertTrue(gh.publish(self.BASE, self.OLD, [self.A, self.B], []))
        self.assertEqual([m["group"] for m in published], [[self.B]])
        gh.status.assert_not_called()

    def test_draft_after_join_cannot_publish_and_next_look_keeps_sibling(self):
        gh, published = self.publisher({1: [{}, {"draft": True}], 2: [{}]})
        self.assertFalse(gh.publish(self.BASE, self.OLD, [self.A, self.B], []))
        self.assertEqual(published, [])
        gh.status.assert_not_called()
        self.assertTrue(gh.publish(self.BASE, self.OLD, [self.B], []))
        self.assertEqual([m["group"] for m in published], [[self.B]])

    def test_withdrawn_probe_does_not_consume_a_clean_base_run(self):
        gh, published = self.publisher({1: [{"draft": True}], 2: [{}]})
        self.assertFalse(gh.publish(self.BASE, self.OLD, [], [[self.B]], probe=self.A))
        self.assertEqual(published, [])
        gh.status.assert_not_called()

    def test_lookup_failure_never_publishes_or_marks_candidates_and_next_look_can(self):
        for observations in ([queue.CommandError("temporary GitHub lookup failure"), {}],
                             [{}, queue.CommandError("temporary GitHub lookup failure"), {}]):
            with self.subTest(observations=observations):
                gh, published = self.publisher({1: list(observations), 2: [{}]})
                with self.assertRaisesRegex(queue.CommandError, "temporary GitHub lookup failure"):
                    gh.publish(self.BASE, self.OLD, [self.A, self.B], [])
                self.assertEqual(published, [])
                gh.status.assert_not_called()
                self.assertTrue(gh.publish(self.BASE, self.OLD, [self.A, self.B], []))
                self.assertEqual([m["group"] for m in published], [[self.A, self.B]])


if __name__ == "__main__":
    unittest.main()
