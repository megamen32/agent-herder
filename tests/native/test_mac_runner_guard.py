import copy
import json
from datetime import datetime, timedelta, timezone
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
DEPLOY = ROOT / "deploy/mac-ci"
sys.path.insert(0, str(DEPLOY))
import worker
import watch
import provenance

NOW = datetime(2026, 12, 31, 12, 0, tzinfo=timezone.utc)
ARM = "aarch64-apple-darwin"
X64 = "x86_64-apple-darwin"


class MacRunner(unittest.TestCase):
    def test_worker_accepts_only_fresh_exact_native_jobs(self):
        now = NOW.timestamp()
        self.assertTrue(worker.valid_job("a" * 40, ARM, ARM, now + 75, ("true", "false"), now))
        self.assertFalse(worker.valid_job("main", ARM, ARM, now + 75, ("true", "false"), now))
        self.assertFalse(worker.valid_job("a" * 40, X64, ARM, now + 75, ("true", "false"), now))
        self.assertFalse(worker.valid_job("a" * 40, ARM, ARM, now - 1, ("true", "false"), now))
        self.assertFalse(worker.valid_job("a" * 40, ARM, ARM, now + 121, ("true", "false"), now))
        self.assertFalse(worker.valid_job("a" * 40, ARM, ARM, now + 75, ("anything",), now))

    def test_watcher_checks_actual_pr_head_and_merge_not_job_name(self):
        run = {"event": "pull_request", "id": 42, "run_attempt": 2, "head_sha": "b" * 40,
               "head_repository": {"id": 4}, "pull_requests": [{"number": 45}]}
        pr = {"number": 45, "state": "open", "draft": False, "head": {"repo": {"id": 4}, "sha": "b" * 40},
              "base": {"repo": {"id": 4}}, "merge_commit_sha": "a" * 40}
        job = {"name": f"macos (macos-15, {ARM}) / Mac request {ARM} 45 {'a' * 40} true false",
               "status": "in_progress", "started_at": NOW.isoformat()}
        receipt = watch.candidate(run, job, pr, 4, NOW)
        self.assertEqual(receipt["key"], f"mac-ci/{ARM}/42/2")
        self.assertEqual(receipt["herder"], "true")
        for path, replacement in [(("head", "repo"), {"id": 9}),
                                  (("head", "sha"), "d" * 40),
                                  (("base", "repo"), {"id": 9}),
                                  (("merge_commit_sha",), "f" * 40)]:
            other = copy.deepcopy(pr)
            section = other if len(path) == 1 else other[path[0]]
            section[path[-1]] = replacement
            with self.subTest(path=path):
                self.assertIsNone(watch.candidate(run, job, other, 4, NOW))
        fork_run = {**run, "head_repository": {"id": 9}}
        self.assertIsNone(watch.candidate(fork_run, job, pr, 4, NOW))
        self.assertIsNone(watch.candidate({**run, "pull_requests": [{"number": 47}]}, job, pr, 4, NOW))
        self.assertIsNone(watch.candidate(run, job, pr, 4, NOW + timedelta(seconds=91)))


    def test_direct_pr_uses_current_draft_and_full_ci_label(self):
        run = {"event": "pull_request", "id": 42, "run_attempt": 2, "head_sha": "b" * 40,
               "head_repository": {"id": 4}, "pull_requests": [{"number": 45}]}
        pr = {"number": 45, "state": "open", "head": {"repo": {"id": 4}, "sha": "b" * 40},
              "base": {"repo": {"id": 4}}, "merge_commit_sha": "a" * 40}
        job = {"name": f"Mac request {ARM} 45 {'a' * 40} false false",
               "status": "in_progress", "started_at": NOW.isoformat()}
        # The workflow may still be running when the owner reverts a PR to
        # draft or removes its full-ci label. The broker must re-read admission.
        for observed, allowed in [
            ({"draft": False, "labels": []}, True),
            ({"draft": True, "labels": [{"name": "full-ci"}]}, True),
            ({"draft": True, "labels": []}, False),
            ({"draft": True, "labels": [{"name": "unrelated"}]}, False),
            ({"draft": True, "labels": None}, False),
            ({"labels": [{"name": "full-ci"}]}, False),
        ]:
            with self.subTest(observed=observed):
                receipt = watch.candidate(run, job, {**pr, **observed}, 4, NOW)
                self.assertEqual(receipt is not None, allowed)
        fork = {**pr, "draft": True, "labels": [{"name": "full-ci"}]}
        fork["head"] = {**fork["head"], "repo": {"id": 9}}
        self.assertIsNone(watch.candidate(run, job, fork, 4, NOW))

    def test_standing_batch_requires_independent_current_provenance(self):
        # Facts stand for separate GitHub reads, not a manifest supplied by the job.
        base, head, joined, tree, tip = (letter * 40 for letter in "abcde")
        run = {"event": "push", "id": 71, "run_attempt": 1, "head_sha": tip,
               "head_branch": "integration", "path": ".github/workflows/integration-ci.yml",
               "status": "in_progress", "head_repository": {"id": 4}}
        job = {"name": f"fleet / Mac request {ARM} batch {tip} false false",
               "status": "in_progress", "started_at": NOW.isoformat()}
        member = {"number": 45, "head": head, "repository_id": 4,
                  "merge": joined, "tree": tree}
        proof = {"main": base, "integration": tip,
                 "manifest": {"base": base, "group": [[45, head]], "members": [member],
                              "tree": tree},
                 "commit": {"sha": tip, "parents": [joined], "tree": tree},
                 "pulls": [{"number": 45, "state": "open", "draft": False,
                            "head": {"sha": head, "repo": {"id": 4}},
                            "base": {"ref": "main", "repo": {"id": 4}}}],
                 "joins": [{"sha": joined, "parents": [base, head], "tree": tree}],
                 "owner_id": 12,
                 "receipt": {"state": "success", "creator": {"id": 12},
                             "context": "mac-ci / batch-provenance", "sha": tip,
                             "description": tree}}
        receipt = watch.candidate(run, job, proof, 4, NOW)
        self.assertIsNotNone(receipt, "an exact independently witnessed batch should be eligible")
        self.assertEqual(receipt["source"], tip)
        self.assertEqual(receipt["key"], f"mac-ci/{ARM}/71/1")
        for path, replacement in [(("pulls", 0, "head", "repo", "id"), 9),
                                  (("pulls", 0, "head", "sha"), "f" * 40),
                                  (("integration",), "f" * 40),
                                  (("main",), "f" * 40),
                                  (("receipt", "creator", "id"), 99),
                                  (("receipt", "sha"), "f" * 40),
                                  (("receipt", "description"), "f" * 40),
                                  (("joins", 0, "tree"), "f" * 40),
                                  (("commit", "parents"), ["f" * 40]),
                                  (("manifest", "group"), [[46, head]]),
                                  (("receipt",), None)]:
            other = copy.deepcopy(proof)
            section = other
            for key in path[:-1]:
                section = section[key]
            section[path[-1]] = replacement
            with self.subTest(path=path):
                self.assertIsNone(watch.candidate(run, job, other, 4, NOW))
        self.assertIsNone(watch.candidate({**run, "head_branch": "random"}, job, proof, 4, NOW))
        self.assertIsNone(watch.candidate({**run, "path": ".github/workflows/arbitrary.yml"}, job, proof, 4, NOW))
        self.assertIsNone(watch.candidate(run, job, proof, 4, NOW + timedelta(seconds=91)))

        # The installed worker has its own public GitHub reads, not broker-supplied facts.
        responses = {"": {"id": 4, "owner": {"id": 12}},
                     "actions/runs/71": run,
                     "actions/runs/71/attempts/1/jobs?per_page=100": {"jobs": [job]},
                     f"git/commits/{tip}": {"sha": tip, "tree": {"sha": tree},
                                            "parents": [{"sha": joined}],
                                            "message": provenance.MARKER + json.dumps(proof["manifest"])},
                     f"commits/{tip}/statuses?per_page=100": [proof["receipt"]],
                     "git/ref/heads/main": {"object": {"sha": base}},
                     "git/ref/heads/integration": {"object": {"sha": tip}},
                     "pulls/45": proof["pulls"][0],
                     f"git/commits/{joined}": {"sha": joined, "tree": {"sha": tree},
                                                "parents": [{"sha": base}, {"sha": head}]}}
        def api(path=""):
            return responses[path]
        self.assertIsNotNone(provenance.verify_run(71, 1, tip, "false", api=api, fresh=True, now=NOW))
        self.assertIsNone(provenance.verify_run(71, 2, tip, "false", api=api))
        self.assertIsNone(provenance.verify_run(71, 1, tip, "true", api=api))
        for seconds, allowed in [(0, True), (90, True), (90.001, False), (-0.001, False)]:
            with self.subTest(worker_freshness_seconds=seconds):
                evidence = provenance.verify_run(71, 1, tip, "false", api=api, fresh=True,
                                                 now=NOW + timedelta(seconds=seconds))
                self.assertEqual(evidence is not None, allowed)
        responses[f"commits/{tip}/statuses?per_page=100"] = []
        self.assertIsNone(provenance.verify_run(71, 1, tip, "false", api=api))


    def test_batch_job_selection_is_pure_and_includes_exact_freshness_bounds(self):
        source = "e" * 40
        name = f"fleet / Mac request {ARM} batch {source} false false"
        def job(started, **changes):
            return {"name": name, "status": "in_progress", "started_at": started.isoformat(), **changes}

        for seconds, expected in [(0, True), (90, True), (90.001, False), (-0.001, False)]:
            selected = job(NOW - timedelta(seconds=seconds))
            with self.subTest(seconds=seconds):
                self.assertEqual(provenance.select_batch_job([selected], source, "false",
                                                            fresh=True, now=NOW) is selected, expected)
        stale = job(NOW - timedelta(seconds=120))
        self.assertIs(provenance.select_batch_job([stale], source, "false", fresh=False, now=NOW), stale)
        for candidate in (job(NOW, status="completed"), job(NOW, name="arbitrary"),
                          job(NOW, started_at="not-a-time"), job(NOW, started_at=None)):
            self.assertIsNone(provenance.select_batch_job([candidate], source, "false", fresh=True, now=NOW))
        self.assertIsNone(provenance.select_batch_job([job(NOW)], source, "true", fresh=True, now=NOW))

    def test_batch_replay_checks_tree_not_just_parents(self):
        base, head, merged, tree = (c * 40 for c in "abcd")
        proof = {"manifest": {"base": base, "members": [
            {"head": head, "merge": merged, "tree": tree}]}}
        self.assertTrue(provenance.replay(proof, lambda a, b: tree if (a, b) == (base, head) else None))
        self.assertFalse(provenance.replay(proof, lambda *_: "e" * 40))
        self.assertFalse(provenance.replay(proof, lambda *_: None))

    def test_batch_replay_against_real_git_merge_tree(self):
        # A fabricated join with the right parents but a different tree must
        # fail even if the manifest repeats that fabricated tree.
        with tempfile.TemporaryDirectory() as repo:
            def git(*args):
                return subprocess.check_output(["git", "-C", repo, *args], text=True,
                                               stderr=subprocess.DEVNULL).strip()
            git("init", "-q")
            git("config", "user.name", "Fixture")
            git("config", "user.email", "fixture@example.invalid")
            git("config", "core.hooksPath", "/dev/null")
            def commit(name):
                (Path(repo) / name).write_text(name)
                git("add", name)
                git("commit", "-qm", name)
                return git("rev-parse", "HEAD")
            base = commit("base")
            git("checkout", "-qb", "first")
            first = commit("first")
            git("checkout", "-qb", "second", base)
            second = commit("second")
            git("checkout", "-q", "--detach", base)
            git("merge", "--no-ff", "-m", "Join #1", first)
            one = git("rev-parse", "HEAD")
            first_tree = git("rev-parse", "HEAD^{tree}")
            git("merge", "--no-ff", "-m", "Join #2", second)
            two = git("rev-parse", "HEAD")
            second_tree = git("rev-parse", "HEAD^{tree}")
            proof = {"manifest": {"base": base, "members": [
                {"head": first, "merge": one, "tree": first_tree},
                {"head": second, "merge": two, "tree": second_tree}]}}
            self.assertTrue(provenance.replay(proof, lambda a, b: git("merge-tree", "--write-tree", a, b)))
            proof["manifest"]["members"][1]["tree"] = first_tree
            self.assertFalse(provenance.replay(proof, lambda a, b: git("merge-tree", "--write-tree", a, b)))

    def test_capacity_is_native_named_idle_with_disk_headroom(self):
        free = 32 * worker.GIB
        self.assertTrue(worker.eligible("arm64", ARM, free, True))
        self.assertFalse(worker.eligible("arm64", X64, free, True))
        self.assertFalse(worker.eligible("arm64", ARM, free - 1, True))
        self.assertFalse(worker.eligible("arm64", ARM, free, False))
        self.assertTrue(watch.capable(f"m1 {ARM} 32 GiB free", "m1", ARM))
        self.assertFalse(watch.capable(f"m1 {ARM} 32 GiB free", "other", ARM))
        self.assertFalse(watch.capable(f"m1 {ARM} 32 GiB free", "m1", X64))
        self.assertFalse(watch.capable("", "m1", ARM))

    def test_unavailable_is_hosted_fallback_not_false_pass(self):
        for code, result in [(0, watch.PASS), (worker.BUILD_FAILURE, watch.FAIL), (1, watch.FALLBACK), (75, watch.FALLBACK), (255, watch.FALLBACK)]:
            self.assertEqual(watch.disposition(code), result)

    def test_missing_native_binding_retries_or_falls_back_before_build(self):
        stub = """
attempt=0
npm() {
    if [ "$1" = ci ]; then attempt=$((attempt + 1)); else echo build-core; fi
}
node() { [ "$attempt" -ge "$required" ]; }
bash() { echo "$2"; [ "$2" != "$failing_phase" ]; }
"""
        # Shell stubs exercise the worker's actual command with no package or Rust build.
        for required, phase, code, output in [
                (2, "", 0, "build-core\nbuild\ntest\n"),
                (3, "", worker.FALLBACK, ""),
                (1, "test", worker.BUILD_FAILURE, "build-core\nbuild\ntest\n")]:
            with self.subTest(required=required, phase=phase):
                env = {"required": str(required), "failing_phase": phase}
                result = subprocess.run(["bash", "-ec", stub + worker.CHECK_COMMAND],
                                        env=env, text=True, capture_output=True)
                self.assertEqual((result.returncode, result.stdout), (code, output),
                                 result.stderr)

    def test_mac_workflow_keeps_the_pr_queue_contract(self):
        workflow = (ROOT / ".github/workflows/macos.yml").read_text()
        types = next(line for line in workflow.splitlines() if "types:" in line)
        for action in ("synchronize", "closed", "labeled", "unlabeled", "ready_for_review"):
            self.assertIn(action, types)
        group = next(line for line in workflow.splitlines() if "group:" in line)
        self.assertIn("github.event.pull_request.number || github.ref", group)
        self.assertIn("github.event.action == 'labeled' || github.event.action == 'unlabeled'", group)
        self.assertIn("github.event.label.name != 'full-ci' && github.run_id || 'active'", group)
        self.assertIn("cancel-in-progress: "+chr(36)+"{{ github.event_name == 'pull_request' }}", workflow)
        select = next(line for line in workflow.splitlines() if line.startswith("    if:"))
        self.assertIn("github.event.action != 'closed'", select)
        self.assertIn("github.event.action != 'unlabeled'", select)
        self.assertIn("github.event.label.name == 'full-ci'", select)
        self.assertIn("!github.event.pull_request.draft", select)

    def test_public_leg_has_only_hosted_runners(self):
        workflow = (ROOT / ".github/workflows/macos-leg.yml").read_text()
        self.assertIn("head.repo.id == github.event.repository.id", workflow)
        self.assertNotIn("self-hosted", workflow)
        self.assertIn("needs.request.outputs.handled != 'true'", workflow)
        self.assertIn("${{ github.sha }} false ${{ inputs.native_watch }}", workflow)
        self.assertIn("needs.request.result == 'success' && "
                      "needs.request.outputs.handled == 'true' && inputs.native_herder", workflow)
        self.assertIn("NATIVE_HERDER: 'true'", workflow)
        self.assertIn("vars.MAC_ARM64_SSH_RUNNER == '1'", workflow)
        self.assertIn("inputs.macos_target == 'aarch64-apple-darwin'", workflow)
        self.assertIn("runner: ${{ inputs.macos_target == 'x86_64-apple-darwin' && "
                      "(github.event_name != 'pull_request' || "
                      "github.event.pull_request.head.repo.full_name == github.repository) && "
                      "vars.MAC_INTEL_RUNNER || inputs.os }}", workflow)
        self.assertNotIn("vars.MAC_INTEL_RUNNER", (ROOT / ".github/workflows/macos.yml").read_text())
        for variable in watch.TARGETS.values():
            self.assertIn(f"vars.{variable}", workflow)
        routing = (ROOT / ".github/workflows/routing.yml").read_text()
        self.assertNotIn("self-hosted", routing)
        self.assertIn("startsWith(inputs.runner, '[')", routing)
        self.assertIn("scripts/macos-native-check.sh build", routing)
        self.assertIn("scripts/macos-native-check.sh test", routing)

    def test_installers_parse_and_credentials_stay_on_broker(self):
        for script in (*DEPLOY.glob("*.sh"), ROOT / "scripts/macos-native-check.sh"):
            subprocess.run(["bash", "-n", str(script)], check=True)
        args = watch.ssh("macm1", "probe")
        self.assertIn("-a", args)
        self.assertIn("StrictHostKeyChecking=yes", args)
        self.assertNotIn("GH_TOKEN", watch.ssh_environment())
        self.assertNotIn("SSH_AUTH_SOCK", watch.ssh_environment())
        profile = worker.policy("/Users/user", "/Users/user/work", "/toolchain", "/node", "/npm")
        self.assertIn('(deny file-read* (subpath "/Users/user"))', profile)
        self.assertIn('(allow file-write* (subpath "/Users/user/work")', profile)


if __name__ == "__main__":
    unittest.main()
