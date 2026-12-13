import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

SPEC = importlib.util.spec_from_file_location("rollout_workflow_policy", Path(__file__).with_name("rollout-rust-http.py"))
rollout = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(rollout)


class WorkflowRolloutPolicy(unittest.TestCase):
    def test_legacy_store_selection_matches_typescript_defaults(self):
        for environment, expected in [
            (b"", "/project/.herder-workflows/workflows.json"),
            (b"OTHER=value\0", "/project/.herder-workflows/workflows.json"),
            (b"AGENT_HERDER_WORKFLOW_STATE=\0", "/project/.herder-workflows/workflows.json"),
            (b"AGENT_HERDER_WORKFLOW_STATE=relative\0", "/project/relative/workflows.json"),
            (b"AGENT_HERDER_WORKFLOW_STATE=alias/../legacy\0", "/project/legacy/workflows.json"),
            (b"AGENT_HERDER_WORKFLOW_STATE=/selected\0", "/selected/workflows.json"),
        ]:
            with self.subTest(environment=environment):
                self.assertEqual(rollout.legacy_workflow_store(environment, Path("/project")), Path(expected))
        for environment, cwd in [
            (b"AGENT_HERDER_WORKFLOW_STATE=/a\0AGENT_HERDER_WORKFLOW_STATE=/b\0", Path("/project")),
            (b"x" * (1024 * 1024 + 1), Path("/project")),
            (b"", Path("relative")),
        ]:
            with self.assertRaisesRegex(ValueError, "legacy_workflow_store_unverifiable"):
                rollout.legacy_workflow_store(environment, cwd)

    def test_legacy_generation_requires_a_running_identified_process(self):
        active = {"LoadState": "loaded", "ActiveState": "active", "MainPID": "42", "InvocationID": "generation"}
        self.assertEqual(rollout.legacy_generation(active), (42, "generation"))
        for field, value in [("LoadState", "not-found"), ("ActiveState", "inactive"),
                             ("ActiveState", "failed"), ("MainPID", "0"),
                             ("MainPID", "not-a-pid"), ("InvocationID", "")]:
            with self.subTest(field=field, value=value):
                self.assertIsNone(rollout.legacy_generation({**active, field: value}))

    def test_stopped_decision_requires_positive_inactive_untriggered_evidence(self):
        stopped = {"LoadState": "loaded", "ActiveState": "inactive", "MainPID": "0", "ControlGroup": "", "TriggeredBy": ""}
        self.assertTrue(rollout.unit_is_stopped(stopped, True))
        self.assertTrue(rollout.unit_is_stopped({**stopped, "ControlGroup": "/old"}, True))
        self.assertFalse(rollout.unit_is_stopped(stopped, False))
        for field, value in [("LoadState", "not-found"), ("ActiveState", "active"),
                             ("ActiveState", "failed"), ("MainPID", "42"),
                             ("TriggeredBy", "herder.socket")]:
            with self.subTest(field=field, value=value):
                self.assertFalse(rollout.unit_is_stopped({**stopped, field: value}, True))
        incomplete = dict(stopped)
        del incomplete["TriggeredBy"]
        self.assertFalse(rollout.unit_is_stopped(incomplete, True))

    def test_rollback_action_never_reissues_an_ambiguous_previous_stop(self):
        cases = [
            (False, False, False, "unchanged"),
            (False, True, False, "confirm_previous_stop"),
            (True, False, False, "restore"),
            (True, True, False, "restore"),
            (False, False, True, "stop_candidate"),
            (False, True, True, "stop_candidate"),
            (True, False, True, "stop_candidate"),
            (True, True, True, "stop_candidate"),
        ]
        for quiesced, attempted, candidate_started, expected in cases:
            with self.subTest(quiesced=quiesced, attempted=attempted, candidate_started=candidate_started):
                self.assertEqual(rollout.rollback_quiescence_action(quiesced, attempted, candidate_started), expected)


class LegacySelectionAdapter(unittest.TestCase):
    def test_process_snapshot_keeps_its_store_alias_and_rejects_changed_generation(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            process = root / "proc" / "42"
            process.mkdir(parents=True)
            project = root / "project"
            project.mkdir()
            selected = project / "selected"
            selected.mkdir()
            shared = root / "owner.workflows.json"
            shared.write_bytes(b"[]")
            (selected / "workflows.json").symlink_to(shared)
            (process / "environ").write_bytes(b"AGENT_HERDER_WORKFLOW_STATE=selected\0")
            (process / "cwd").symlink_to(project, target_is_directory=True)
            active = {"LoadState": "loaded", "ActiveState": "active", "MainPID": "42", "InvocationID": "old-generation"}
            for after in [active, {**active, "InvocationID": "changed"}, {**active, "MainPID": "43"}]:
                with self.subTest(after=after), patch.object(rollout, "unit_status", side_effect=[active, after]):
                    if after != active:
                        with self.assertRaisesRegex(ValueError, "legacy_workflow_store_unverifiable"):
                            rollout.legacy_workflow_stores("fixture.service", root / "proc")
                    else:
                        stores, generation = rollout.legacy_workflow_stores("fixture.service", root / "proc")
                        self.assertEqual(stores, [selected / "workflows.json"])
                        self.assertEqual(stores[0].resolve(), shared)
                        self.assertEqual(generation, (42, "old-generation"))
            with patch.object(rollout, "unit_status", return_value={**active, "ActiveState": "inactive", "MainPID": "0"}) as status:
                with self.assertRaisesRegex(ValueError, "legacy_workflow_store_unverifiable"):
                    rollout.legacy_workflow_stores("fixture.service", root / "proc")
                self.assertEqual(status.call_count, 1)

            cgroup = root / "cgroup"
            cgroup.mkdir()
            (cgroup / "cgroup.controllers").touch()
            changed = "LoadState=loaded\nActiveState=active\nMainPID=42\nControlGroup=/herder.service\nTriggeredBy=\nInvocationID=changed\n"
            stop_marker = Mock()
            with patch.object(rollout.subprocess, "run", return_value=Mock(stdout=changed)) as command:
                with self.assertRaisesRegex(ValueError, "legacy_workflow_store_unverifiable"):
                    rollout.quiesce_unit("fixture.service", cgroup,
                                         expected_generation=(42, "old-generation"), on_stop=stop_marker)
                self.assertEqual(command.call_count, 1, "a changed previous generation must not be stopped")
                self.assertEqual(command.call_args.args[0][:3], ["systemctl", "--user", "show"])
                stop_marker.assert_not_called()


if __name__ == "__main__":
    unittest.main()
