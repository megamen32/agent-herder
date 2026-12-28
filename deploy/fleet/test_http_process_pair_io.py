"""One tiny real staging roundtrip; no authority, service or lease effects."""
import copy
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import tempfile
import subprocess
import sys
import unittest
from unittest import mock
from types import SimpleNamespace

def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(filename))
    module = importlib.util.module_from_spec(spec); spec.loader.exec_module(module)
    return module

builder = load("pair_builder", "build-rust-http.py")
checker = load("pair_checker", "check-rust-http.py")
rollout = load("pair_rollout", "rollout-rust-http.py")
dev = load("pair_dev", "dev-release.py")

def pair_swap(old, new, content, instance):
    return rollout.pair.ProfileSwap(str(old), str(new), content, instance)


class Staging(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name).resolve()
        def artifact(name, content):
            path = self.root / name; path.write_bytes(content); path.chmod(0o500)
            return path
        self.http = artifact("http", b"tiny HTTP fixture, never executed")
        self.worker = artifact("worker", b"tiny worker fixture, never executed")
        self.marker = artifact("marker.py", b"tiny marker fixture, never executed")
        self.profile = artifact("owner.json", json.dumps({"owner": {"principal": "owner-a", "node": "node-a"}}).encode())
        execution = self.root / "executions"; execution.mkdir(mode=0o700)
        resources = self.root / "resources"; resources.mkdir(mode=0o700)
        scratch = self.root / ".tmp/expiring"; scratch.mkdir(parents=True, mode=0o700)
        def identity(path):
            st = path.stat(); return {"path": str(path), "device": st.st_dev, "inode": st.st_ino}
        self.config = {"version": 1, "node_ref": "node-a", "worker": str(self.worker),
                       "execution_root": str(execution), "resources": {
                           "storage_id": "resource-a", "authority_node": "node-a", "schema": "v1",
                           "root": str(resources), "route": {"type": "local"}}, "administrators": ["owner-a"],
                       "scratch_policy": {"version": 1, "policy_ref": "policy-a", "execution_store": identity(execution),
                                          "scratch_root": identity(scratch), "minimum_available_bytes": 1,
                                          "max_task_bytes": 1, "max_reserved_bytes": 2, "retention_hours": 24,
                                          "marker_program": str(self.marker), "marker_sha256": builder.digest(self.marker)}}
        self.input = self.root / "input.json"
        self.input.write_text(json.dumps(self.config)); self.input.chmod(0o600)
        # This fixture owns an already provisioned authority. Deployment does not create it.
        self.storage = resources / "storage.json"
        self.storage.write_text(json.dumps({"schema": "v1", "storage_id": "resource-a"}))
        self.storage.chmod(0o600)
        self.catalog, self.sha = self.root / "fleet", "a" * 40

    def build(self, **overrides):
        kwargs = dict(process_worker=self.worker, process_config=self.input,
                      process_source_sha=self.sha, owner_profiles=[self.profile])
        kwargs.update(overrides)
        return builder.build_candidate(self.http, self.catalog, self.sha, 18787, **kwargs)

    def test_roundtrip_pins_pair_and_does_not_provision_state(self):
        manifest = self.build(); release = self.catalog / "releases" / self.sha
        self.assertEqual(self.build(), manifest)
        self.assertEqual(checker.check_candidate(release), manifest)
        self.assertEqual(rollout.candidate(self.catalog, self.sha), (release, manifest))
        staged = json.loads((release / "process-config.json").read_text())
        self.assertEqual(staged, dict(self.config, worker=str(release / "herder_process_worker")))
        self.assertEqual(json.loads(self.input.read_text()), self.config)
        for key in ("execution_root",):
            self.assertEqual(list(Path(self.config[key]).iterdir()), [])
        self.assertEqual(list(Path(self.config["resources"]["root"]).iterdir()), [self.storage])
        self.assertEqual(json.loads(self.storage.read_text()), {"schema": "v1", "storage_id": "resource-a"})
        command = rollout.render_service_command(release / "herder-http", 18787, [self.profile],
                                                Path("/web"), "https://example.test", Path("/auth"),
                                                manifest["process_runtime"])
        self.assertIn(b"ExecStart=/usr/bin/env HERDER_PROCESS_CONFIG=", command)
        self.assertEqual(rollout.launch_endpoint(command, release / "herder-http", manifest["process_runtime"]),
                         (18787, "https://example.test"))
        with self.assertRaises(ValueError):
            rollout.launch_endpoint(command, release / "herder-http")
        previous = "b" * 40
        backup = self.catalog / "rollback" / (self.sha + "-before-" + previous[:8]); backup.mkdir(parents=True)
        node = {"sourceSha": self.sha, "runtime": "rust-http", "unit": "test.service",
                "binary": str(release / "herder-http"), "binarySha256": manifest["binary_sha256"], "port": 18787}
        saved = json.dumps(node).encode()
        (backup / "node-config.json").write_bytes(saved)
        (backup / "zzzz-rust-runtime.conf").write_bytes(command)
        (backup / "current-target").write_text(str(release) + "\n")
        (self.catalog / "ci-receipts").mkdir()
        (self.catalog / "ci-receipts" / (previous + ".rust.json")).write_text(json.dumps({
            "state": "completed", "sha": previous, "backup": str(backup)}))
        self.assertEqual(rollout.restoration_snapshot(self.catalog, "test.service", previous, self.sha,
                         release / "herder-http", manifest["binary_sha256"]),
                         (saved, command, 18787, "https://example.test"))
        staged["administrators"] = ["foreign"]
        (release / "process-config.json").chmod(0o600)
        (release / "process-config.json").write_text(json.dumps(staged))
        for validate in (lambda: checker.check_candidate(release), lambda: rollout.candidate(self.catalog, self.sha)):
            with self.assertRaises(ValueError): validate()

    def test_partial_source_or_unknown_state_refused_before_staging(self):
        for overrides in ({"process_worker": None}, {"owner_profiles": []}, {"process_source_sha": "b" * 40}):
            with self.subTest(overrides=overrides):
                with self.assertRaises(ValueError): self.build(**overrides)
                self.assertFalse(self.catalog.exists())
        Path(self.config["execution_root"], "foreign").write_text("unidentified")
        with self.assertRaises(ValueError): self.build()
        self.assertFalse(self.catalog.exists())

    def test_nofollow_and_bounded_documents(self):
        link = self.root / "link.json"; link.symlink_to(self.input)
        with self.assertRaises(ValueError): checker.observe_path(str(link), document=True)
        large = self.root / "large.json"; large.write_bytes(b" " * (1024 * 1024 + 1))
        with self.assertRaises(ValueError): checker.observe_path(str(large), document=True)
        duplicate = self.root / "duplicate.json"; duplicate.write_text('{"a":1,"a":2}')
        with self.assertRaises(ValueError): checker.observe_path(str(duplicate), document=True)

    def test_actual_process_selection_and_tampered_companion_are_rejected(self):
        manifest = self.build(); release = self.catalog / "releases" / self.sha
        selected = manifest["process_runtime"]["config"]
        with subprocess.Popen([sys.executable, "-I", "-B", "-c", "import sys; sys.stdin.buffer.read(1)"],
                              stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                              env={"HERDER_PROCESS_CONFIG": selected}) as child:
            try:
                # This owns a tiny inert interpreter, not an HTTP/worker stand.
                observed = dict(manifest, binary_sha256=rollout.process_digest(child.pid))
                generation = (child.pid, "fixture")
                self.assertEqual(rollout.process_config_selection(child.pid), selected)
                self.assertEqual(rollout.verify_process_selection(observed, release, generation)["node_ref"], "node-a")
                with self.assertRaises(ValueError):
                    rollout.verify_process_selection({k: v for k, v in observed.items() if k != "process_runtime"},
                                                     release, generation)
                worker = release / "herder_process_worker"; worker.chmod(0o600); worker.write_bytes(b"changed")
                with self.assertRaises(ValueError): rollout.verify_process_selection(observed, release, generation)
            finally:
                child.communicate(b"x", timeout=3)

    def test_wrapper_passes_explicit_pair_profiles_and_web_root(self):
        common = ["--rust-binary", str(self.http), "--catalog", str(self.catalog),
                  "--process-worker", str(self.worker), "--process-config", str(self.input),
                  "--process-source-sha", self.sha, "--web-root", "/actual/web"]
        profiles = ["/owner/" + str(n) for n in range(6)]
        for profile in profiles: common.extend(("--trusted-owner-profile", profile))
        args = dev.parser().parse_args(common + ["build", "--sha", self.sha])
        command = dev.build_command(args, self.sha)
        self.assertIn("--process-config", command)
        self.assertEqual([command[i + 1] for i, v in enumerate(command) if v == "--trusted-owner-profile"], profiles)
        promotion = dev.promote_command(args, self.sha, "b" * 40)
        for flag, value in (("--web-root", "/actual/web"),
                            ("--resource", args.unit)):
            self.assertEqual(promotion[promotion.index(flag) + 1], value)
        self.assertEqual([promotion[i + 1] for i, v in enumerate(promotion) if v == "--trusted-owner-profile"], profiles)

    def test_promote_drop_refusal_and_exact_snapshot_rollback(self):
        new = self.build(); old_sha = "b" * 40
        old = builder.build_candidate(self.http, self.catalog, old_sha, 18787)
        old_release = self.catalog / "releases" / old_sha
        config, dropin, current = self.catalog / "node-config.json", self.root / "unit.conf", self.catalog / "current"
        node = {"sourceSha": old_sha, "runtime": "rust-http", "binary": old["binary"],
                "binarySha256": old["binary_sha256"], "unit": "test.service", "port": 18787}
        original_config = (json.dumps(node, sort_keys=True) + "\n").encode()
        original_command = rollout.render_service_command(Path(old["binary"]), 18787, [self.profile],
                                                           Path("/web"), "https://example.test", Path("/auth"))
        config.write_bytes(original_config); dropin.write_bytes(original_command); current.symlink_to(old_release)
        live = {"binary": old["binary"], "generation": (1, "1" * 32), "selection": None}
        selections = {1: None}
        commands = []
        def generation(unit, binary):
            return live["generation"] if str(binary) == live["binary"] else None
        def run(command, **kwargs):
            commands.append(command)
            if command == ["systemctl", "--user", "start", args.unit]:
                # The real launch point: the unit comes up with the drop-in just written.
                selected_node = json.loads(config.read_bytes())
                selected = rollout.pair.parse_launch(dropin.read_bytes(), selected_node["binary"])
                pid = live["generation"][0] + 1
                live.update(binary=selected_node["binary"], generation=(pid, str(pid) * 32))
                selections[pid] = selected["process_config"]
            return SimpleNamespace(returncode=0)
        args = SimpleNamespace(fleet_dir=self.catalog, unit="test.service", sha=self.sha, previous_sha=old_sha,
                               rollback=False, public_origin="https://example.test", port=18787,
                               owner_profiles=[self.profile], web_root=Path("/web"), auth_config=Path("/auth"),
                               restart_cmd="restart-fixture")
        with mock.patch.object(rollout, "paths", return_value={"config": config, "dropin": dropin, "current": current}), \
             mock.patch.object(rollout, "active_generation", side_effect=generation), \
             mock.patch.object(rollout, "process_digest", return_value=new["binary_sha256"]), \
             mock.patch.object(rollout, "process_config_selection", side_effect=lambda pid: selections[pid]), \
             mock.patch.object(rollout, "quiesce_unit"), \
             mock.patch.object(rollout, "mcp_ready", return_value=True), \
             mock.patch.object(rollout.subprocess, "run", side_effect=run):
            result = rollout.apply(args, mock.Mock())
            self.assertEqual(result["process_runtime"], new["process_runtime"])
            promoted = config.read_bytes(), dropin.read_bytes(), os.readlink(current), list(commands)
            args.sha, args.previous_sha = old_sha, self.sha
            with self.assertRaisesRegex(ValueError, "enrollment_would_be_dropped"):
                rollout.apply(args, mock.Mock())
            self.assertEqual((config.read_bytes(), dropin.read_bytes(), os.readlink(current), commands), promoted)
            args.rollback = True
            result = rollout.apply(args, mock.Mock())
            self.assertEqual(result["sha"], old_sha)
            self.assertEqual((config.read_bytes(), dropin.read_bytes(), os.readlink(current)),
                             (original_config, original_command, str(old_release)))
            self.assertIsNone(selections[live["generation"][0]])

    def test_new_owner_profile_is_appended_only_when_named_and_rollback_drops_it(self):
        extra = self.root / "claude.json"
        extra.write_bytes(self.profile.read_bytes()); extra.chmod(0o500)
        new = self.build(owner_profiles=[self.profile, extra]); old_sha = "b" * 40
        old = builder.build_candidate(self.http, self.catalog, old_sha, 18787)
        old_release = self.catalog / "releases" / old_sha
        config, dropin, current = self.catalog / "node-config.json", self.root / "unit.conf", self.catalog / "current"
        node = {"sourceSha": old_sha, "runtime": "rust-http", "binary": old["binary"],
                "binarySha256": old["binary_sha256"], "unit": "test.service", "port": 18787}
        original_config = (json.dumps(node, sort_keys=True) + "\n").encode()
        original_command = rollout.render_service_command(Path(old["binary"]), 18787, [self.profile],
                                                           Path("/web"), "https://example.test", Path("/auth"))
        config.write_bytes(original_config); dropin.write_bytes(original_command); current.symlink_to(old_release)
        live = {"binary": old["binary"], "generation": (1, "1" * 32)}
        selections = {1: None}
        def generation(unit, binary):
            return live["generation"] if str(binary) == live["binary"] else None
        def run(command, **kwargs):
            if command == ["systemctl", "--user", "start", args.unit]:
                selected_node = json.loads(config.read_bytes())
                selected = rollout.pair.parse_launch(dropin.read_bytes(), selected_node["binary"])
                pid = live["generation"][0] + 1
                live.update(binary=selected_node["binary"], generation=(pid, str(pid) * 32))
                selections[pid] = selected["process_config"]
            return SimpleNamespace(returncode=0)
        args = SimpleNamespace(fleet_dir=self.catalog, unit="test.service", sha=self.sha, previous_sha=old_sha,
                               rollback=False, public_origin="https://example.test", port=18787,
                               owner_profiles=[self.profile, extra], web_root=Path("/web"), auth_config=Path("/auth"),
                               restart_cmd="restart-fixture", add_owner_profiles=[])
        with mock.patch.object(rollout, "paths", return_value={"config": config, "dropin": dropin, "current": current}), \
             mock.patch.object(rollout, "active_generation", side_effect=generation), \
             mock.patch.object(rollout, "process_digest", return_value=new["binary_sha256"]), \
             mock.patch.object(rollout, "process_config_selection", side_effect=lambda pid: selections[pid]), \
             mock.patch.object(rollout, "quiesce_unit"), \
             mock.patch.object(rollout, "mcp_ready", return_value=True), \
             mock.patch.object(rollout.subprocess, "run", side_effect=run):
            with self.assertRaisesRegex(ValueError, "public_configuration_changed"):
                rollout.apply(args, mock.Mock())
            self.assertEqual((config.read_bytes(), dropin.read_bytes()), (original_config, original_command))
            args.add_owner_profiles = [extra]
            rollout.apply(args, mock.Mock())
            launch = rollout.pair.parse_launch(dropin.read_bytes(), json.loads(config.read_bytes())["binary"])
            self.assertEqual(launch["profiles"], [str(self.profile), str(extra)])
            args.sha, args.previous_sha, args.rollback = old_sha, self.sha, True
            rollout.apply(args, mock.Mock())
            # The old release does not know the new profile: rollback restores the previous drop-in without it.
            self.assertEqual((config.read_bytes(), dropin.read_bytes(), os.readlink(current)),
                             (original_config, original_command, str(old_release)))
            self.assertNotIn(str(extra), dropin.read_text())

    def test_named_profile_swap_is_applied_only_when_verified_and_rollback_restores_the_old_profile(self):
        def owner_profile(name, instance, extra=""):
            body = json.dumps({"owner": {"principal": "owner-a", "node": "node-a", "instance": instance, "x": extra}}).encode()
            path = self.root / name; path.write_bytes(body); path.chmod(0o400)
            return path, body
        old_profile, _ = owner_profile("profile-process-leases-old.json", "zcode-local")
        body = json.dumps({"owner": {"principal": "owner-a", "node": "node-a", "instance": "zcode-local", "x": "rust"}}).encode()
        new_profile = self.root / ("profile-zcode-local-" + hashlib.sha256(body).hexdigest() + ".json")
        new_profile.write_bytes(body); new_profile.chmod(0o400)
        new = self.build(owner_profiles=[self.profile, new_profile]); old_sha = "b" * 40
        old = builder.build_candidate(self.http, self.catalog, old_sha, 18787)
        old_release = self.catalog / "releases" / old_sha
        config, dropin, current = self.catalog / "node-config.json", self.root / "unit.conf", self.catalog / "current"
        node = {"sourceSha": old_sha, "runtime": "rust-http", "binary": old["binary"],
                "binarySha256": old["binary_sha256"], "unit": "test.service", "port": 18787}
        original_config = (json.dumps(node, sort_keys=True) + "\n").encode()
        original_command = rollout.render_service_command(Path(old["binary"]), 18787, [self.profile, old_profile],
                                                           Path("/web"), "https://example.test", Path("/auth"))
        config.write_bytes(original_config); dropin.write_bytes(original_command); current.symlink_to(old_release)
        live = {"binary": old["binary"], "generation": (1, "1" * 32)}
        selections = {1: None}
        def generation(unit, binary):
            return live["generation"] if str(binary) == live["binary"] else None
        def run(command, **kwargs):
            if command == ["systemctl", "--user", "start", args.unit]:
                selected_node = json.loads(config.read_bytes())
                selected = rollout.pair.parse_launch(dropin.read_bytes(), selected_node["binary"])
                pid = live["generation"][0] + 1
                live.update(binary=selected_node["binary"], generation=(pid, str(pid) * 32))
                selections[pid] = selected["process_config"]
            return SimpleNamespace(returncode=0)
        args = SimpleNamespace(fleet_dir=self.catalog, unit="test.service", sha=self.sha, previous_sha=old_sha,
                               rollback=False, public_origin="https://example.test", port=18787,
                               owner_profiles=[self.profile, new_profile], web_root=Path("/web"), auth_config=Path("/auth"),
                               restart_cmd="restart-fixture", add_owner_profiles=[], swap_owner_profiles=[])
        def attempt(swaps):
            args.swap_owner_profiles = swaps
            with self.assertRaisesRegex(ValueError, "public_configuration_changed"):
                rollout.apply(args, mock.Mock())
            self.assertEqual((config.read_bytes(), dropin.read_bytes()), (original_config, original_command))
        with mock.patch.object(rollout, "paths", return_value={"config": config, "dropin": dropin, "current": current}), \
             mock.patch.object(rollout, "active_generation", side_effect=generation), \
             mock.patch.object(rollout, "process_digest", return_value=new["binary_sha256"]), \
             mock.patch.object(rollout, "process_config_selection", side_effect=lambda pid: selections[pid]), \
             mock.patch.object(rollout, "quiesce_unit"), \
             mock.patch.object(rollout, "mcp_ready", return_value=True), \
             mock.patch.object(rollout.subprocess, "run", side_effect=run):
            attempt([])                                                      # the real refusal, no flag
            args.drop_owner_profiles = [str(old_profile)]                    # named to leave, but another one appears
            attempt([])
            args.drop_owner_profiles = []
            args.swap_owner_profiles = [f"{old_profile}={new_profile}"]
            rollout.apply(args, mock.Mock())
            launch = rollout.pair.parse_launch(dropin.read_bytes(), json.loads(config.read_bytes())["binary"])
            self.assertEqual(launch["profiles"], [str(self.profile), str(new_profile)])
            args.sha, args.previous_sha, args.rollback = old_sha, self.sha, True
            rollout.apply(args, mock.Mock())
            self.assertEqual((config.read_bytes(), dropin.read_bytes(), os.readlink(current)),
                             (original_config, original_command, str(old_release)))
            self.assertIn(str(old_profile), dropin.read_text())
            self.assertNotIn(str(new_profile), dropin.read_text())

    def test_swap_evidence_reads_the_name_the_content_and_the_instance(self):
        def write(name, instance, extra=""):
            path = self.root / name; path.write_bytes(json.dumps({"owner": {"instance": instance, "x": extra}}).encode())
            path.chmod(0o400); return path
        old = write("profile-process-leases-old.json", "zcode-local")
        good_body = json.dumps({"owner": {"instance": "zcode-local", "x": "r"}}).encode()
        good = self.root / ("profile-zcode-local-" + hashlib.sha256(good_body).hexdigest() + ".json")
        good.write_bytes(good_body); good.chmod(0o400)
        liar = write("profile-zcode-local-" + "0" * 64 + ".json", "zcode-local", "other")
        stranger_body = json.dumps({"owner": {"instance": "opencode-local"}}).encode()
        stranger = self.root / ("profile-opencode-local-" + hashlib.sha256(stranger_body).hexdigest() + ".json")
        stranger.write_bytes(stranger_body); stranger.chmod(0o400)
        loose = write("profile-zcode-local-loose.json", "zcode-local"); loose.chmod(0o644)
        def evidence(new):
            args = SimpleNamespace(add_owner_profiles=[], swap_owner_profiles=[f"{old}={new}"])
            return rollout.profile_swap.allowances(args)[1][0]
        self.assertEqual(evidence(good), pair_swap(old, good, True, True))
        self.assertEqual(evidence(liar), pair_swap(old, liar, False, True))
        self.assertEqual(evidence(stranger), pair_swap(old, stranger, True, False))
        with self.assertRaises(ValueError):
            evidence(loose)
        with self.assertRaises(ValueError):
            evidence(self.root / "missing.json")

    def profile_alias(self):
        actual = self.root / "profile-target"; actual.mkdir(mode=0o700)
        target = actual / self.profile.name
        target.write_bytes(self.profile.read_bytes()); target.chmod(0o400)
        alias = self.root / "profile-alias"; alias.symlink_to(actual, target_is_directory=True)
        self.profile = alias / target.name
        return alias, target

    def test_existing_profile_ancestor_alias_keeps_selected_spelling(self):
        alias, target = self.profile_alias()
        manifest = self.build(); release = self.catalog / "releases" / self.sha
        binding = manifest["process_runtime"]["owner_profiles"][0]
        self.assertEqual(binding["path"], str(self.profile))
        self.assertEqual(binding["resolved_path"], str(target))
        self.assertEqual((binding["device"], binding["inode"]), (target.stat().st_dev, target.stat().st_ino))
        self.assertEqual(binding["links"][0]["path"], str(alias))
        self.assertEqual(checker.check_candidate(release), manifest)
        command = rollout.render_service_command(release / "herder-http", 18787, [self.profile], Path("/web"),
                                                 "https://example.test", Path("/auth"), manifest["process_runtime"])
        rollout.launch_endpoint(command, release / "herder-http", manifest["process_runtime"])
        self.assertIn(str(self.profile).encode(), command)
        with self.assertRaises(ValueError): checker.observe_path(str(self.profile), document=True)

    def test_a_release_outlives_a_new_link_or_file_that_says_the_same_and_no_other_change(self):
        # 27.12.2026: a chown touched a link above two profiles, and neither a rollout nor the way back started.
        alias, target = self.profile_alias()
        manifest = self.build(); release = self.catalog / "releases" / self.sha
        saved = self.root / "saved-alias"; alias.rename(saved)
        alias.symlink_to(target.parent, target_is_directory=True)
        self.assertEqual(checker.check_candidate(release), manifest)
        content = target.read_bytes(); target.rename(target.with_name("saved-target"))
        target.write_bytes(content); target.chmod(0o400)
        self.assertEqual(rollout.candidate(self.catalog, self.sha), (release, manifest))
        self.assertEqual(self.build(), manifest, "a build after its plan finds its own release")
        target.chmod(0o600)
        with self.assertRaises(ValueError): checker.check_candidate(release)
        target.write_bytes(content + b" "); target.chmod(0o400)
        with self.assertRaises(ValueError): checker.check_candidate(release)
        target.unlink(); target.with_name("saved-target").rename(target)
        other = self.root / "other-profile-target"; other.mkdir(mode=0o700)
        (other / target.name).write_bytes(target.read_bytes()); (other / target.name).chmod(0o400)
        alias.unlink(); alias.symlink_to(other, target_is_directory=True)
        with self.assertRaises(ValueError): rollout.candidate(self.catalog, self.sha)

    def test_profile_leaf_alias_is_not_adopted(self):
        leaf = self.root / "leaf-profile.json"; leaf.symlink_to(self.profile)
        self.profile = leaf
        with self.assertRaises(ValueError): self.build()
        self.assertFalse(self.catalog.exists())

    def test_profile_alias_change_during_capture_is_refused(self):
        alias, target = self.profile_alias()
        original_observer = checker.observe_path
        other = self.root / "racing-target"; other.mkdir(mode=0o700)
        (other / target.name).write_bytes(target.read_bytes()); (other / target.name).chmod(0o400)
        def racing_observer(path, **kwargs):
            observed = original_observer(path, **kwargs)
            alias.unlink(); alias.symlink_to(other, target_is_directory=True)
            return observed
        with mock.patch.object(checker, "observe_path", side_effect=racing_observer):
            with self.assertRaisesRegex(ValueError, "profile_changed_during_read"):
                checker.observe_profile(str(self.profile))


if __name__ == "__main__":
    unittest.main()
