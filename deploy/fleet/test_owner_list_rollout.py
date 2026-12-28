"""Rollout side of the owner list: the flag survives a promotion, promoted entries leave the list,
and a failed promotion puts the previous list back."""
import importlib.util
import json
from argparse import Namespace
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

import browser_runner_rollout as runners
import http_process_pair as pair
import owner_list as lists

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("rollout_rust_http_owner_list", ROOT / "deploy/fleet/rollout-rust-http.py")
rollout = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rollout)


def profile(instance, executable):
    return json.dumps({"owner": {"kind": "chatgpt", "instance": instance, "executable": executable},
                       "generation": "pinned"}).encode()


class RenderAndParse(unittest.TestCase):
    def test_the_list_flag_round_trips_through_the_launch_parser(self):
        binary = Path("/rel/herder-http")
        command = rollout.render_service_command(binary, 18787, [Path("/a.json"), Path("/b.json")], Path("/web"),
                                                 "https://agent.example", Path("/auth.json"), None, "/owners.json")
        launch = pair.parse_launch(command, str(binary))
        self.assertEqual(launch["owner_list"], "/owners.json")
        self.assertEqual(launch["profiles"], ["/a.json", "/b.json"])
        self.assertEqual((launch["port"], launch["auth_config"], launch["web_root"]),
                         (18787, "/auth.json", "/web"))
        self.assertEqual(rollout.launch_endpoint(command, binary), (18787, "https://agent.example"))

    def test_without_the_flag_the_command_is_what_it_was(self):
        binary = Path("/rel/herder-http")
        command = rollout.render_service_command(binary, 18787, [Path("/a.json")], Path("/web"), "https://x.example")
        self.assertNotIn(b"owner-profile-list", command)
        self.assertIsNone(pair.parse_launch(command, str(binary))["owner_list"])


class PromotionWithTheList(unittest.TestCase):
    def setUp(self):
        patcher = patch.object(runners, "trusted")
        patcher.start()
        self.addCleanup(patcher.stop)
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        root = Path(self.directory.name).resolve()
        self.root = root
        self.old, self.new = root / "old" / "herder_native_stdio", root / "new" / "herder_native_stdio"
        for path, body in ((self.old, b"old"), (self.new, b"new")):
            path.parent.mkdir()
            path.write_bytes(body)
        self.args_maha, self.args_pro = root / "maha-srv.json", root / "pro100-srv.json"
        self.args_maha.write_bytes(profile("chatgpt-maha-srv", str(self.old)))
        self.args_pro.write_bytes(profile("chatgpt-pro100-srv", str(self.old)))
        self.listed_maha = root / "listed-maha.json"
        self.listed_maha.write_bytes(profile("chatgpt-maha-srv", str(self.old)))
        self.other = root / "other.json"
        self.other.write_bytes(profile("process-leases", "/elsewhere/herder_native_stdio"))
        self.list_path = root / "owners.json"
        self.list_bytes = lists.render_list([str(self.listed_maha), str(self.other)])
        self.list_path.write_bytes(self.list_bytes)
        self.tokens = ["herder", "--trusted-owner-profile", str(self.args_maha), "--trusted-owner-profile",
                       str(self.args_pro), "--owner-profile-list", str(self.list_path), "--listen", "127.0.0.1:1"]
        self.launch = {"profiles": [str(self.args_maha), str(self.args_pro)], "process_config": None,
                       "port": 18787, "public_origin": "https://x.example", "auth_config": None,
                       "owner_list": str(self.list_path)}
        self.args = Namespace(chatgpt_runner=[str(self.new), "old", "new"], port=18787, public_origin=None,
                              auth_config=None, expect_missing=[], owner_profile_list=None)
        self.digest = lambda path: "new" if path == self.new else "old"

    def prepare(self, tokens=None, launch=None, args=None):
        rows = [("chatgpt-maha-srv", 1, str(self.old), "old"), ("chatgpt-pro100-srv", 2, str(self.old), "old")]
        with patch.object(runners, "children", return_value=rows):
            return runners.prepare(args or self.args, launch or self.launch, self.root / "backup", 7,
                                   self.digest, Path.write_bytes, tokens=tokens or self.tokens)

    def test_promotion_keeps_the_flag_and_removes_the_promoted_entries_from_the_list(self):
        args, expected, change = self.prepare()
        self.assertEqual(set(expected), {"chatgpt-maha-srv", "chatgpt-pro100-srv"})
        self.assertEqual([Path(p).name.rsplit("-", 1)[0] for p in args],
                         ["profile-chatgpt-maha-srv", "profile-chatgpt-pro100-srv"])
        path, old, new = change
        self.assertEqual((path, old), (self.list_path, self.list_bytes))
        self.assertEqual(lists.parse_list(new), [str(self.other)])

    def test_the_flag_in_the_running_command_must_match_the_drop_in(self):
        with self.assertRaisesRegex(ValueError, "differ from requested launch"):
            self.prepare(launch=dict(self.launch, owner_list=None))

    def test_introducing_the_list_creates_it_empty_and_keeps_the_arguments(self):
        tokens = [t for t in self.tokens if t not in ("--owner-profile-list", str(self.list_path))]
        launch = dict(self.launch, owner_list=None)
        target = self.root / "fresh" / "owners.json"
        (self.root / "fresh").mkdir()
        args = Namespace(**{**vars(self.args), "owner_profile_list": str(target)})
        profiles, expected, change = self.prepare(tokens=tokens, launch=launch, args=args)
        self.assertEqual(change[:2], (target, None))
        self.assertEqual(lists.parse_list(change[2]), [])
        self.assertEqual(len(profiles), 2)

    def test_no_list_change_when_no_listed_entry_is_promoted(self):
        self.list_path.write_bytes(lists.render_list([str(self.other)]))
        _, _, change = self.prepare()
        self.assertIsNone(change)


class ApplyRestoresTheList(unittest.TestCase):
    def test_failed_promotion_restores_the_previous_list_and_drop_in_with_the_flag(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            old, new = "a" * 40, "b" * 40
            list_path = root / "owners.json"
            old_list = lists.render_list([str(root / "listed.json")])
            list_path.write_bytes(old_list)
            args = Namespace(fleet_dir=root, unit="herder.service", previous_sha=old, sha=new, rollback=False,
                             public_origin=None, port=18787, auth_config=None, owner_profiles=None,
                             web_root=root, chatgpt_runner=["runner", "old", "new"])
            state = {key: root / key for key in ("config", "current", "dropin")}
            binary = root / old / "herder-http"
            state["current"].symlink_to(root / old)
            original = rollout.render_service_command(binary, 18787, [root / "old-profile"], root,
                                                      rollout.DEFAULT_PUBLIC_ORIGIN, None, None, str(list_path))
            state["dropin"].write_bytes(original)
            state["config"].write_text(json.dumps({"sourceSha": old, "runtime": "rust-http", "binary": str(binary)}))
            new_list = lists.render_list([])
            starts = []

            def command(argv, **kwargs):
                if "start" in argv:
                    starts.append((state["dropin"].read_bytes(), list_path.read_bytes()))

            change = (list_path, old_list, new_list)
            with (patch.object(rollout, "paths", return_value=state),
                  patch.object(rollout, "candidate", side_effect=lambda c, sha: (root / sha, {"binary_sha256": "fixture"})),
                  patch.object(rollout, "active_generation", return_value=(42, "live")),
                  patch.object(rollout.runners, "prepare", return_value=([str(root / "new-profile")],
                                                                          {"chatgpt-maha": ("new", "new")}, change)),
                  patch.object(rollout.runners, "children", return_value=[("chatgpt-maha", 43, "new", "old")]),
                  patch.object(rollout, "quiesce_unit"), patch.object(rollout, "mcp_ready", return_value=True),
                  patch.object(rollout.subprocess, "run", side_effect=command)):
                with self.assertRaisesRegex(ValueError, "unexpected or duplicate runner"):
                    rollout.apply(args, Mock())
            promoted_dropin, promoted_list = starts[0]
            self.assertIn(f"--owner-profile-list {list_path}".encode(), promoted_dropin)
            self.assertEqual(promoted_list, new_list)
            self.assertEqual(starts[-1][0], original)
            self.assertEqual(list_path.read_bytes(), old_list)


if __name__ == "__main__":
    unittest.main()
