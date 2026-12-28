"""Pure decisions for optional HTTP worker/config enrollment."""
import copy
import unittest

import http_process_pair as pair

SHA = "a" * 40
RELEASE = "/fixture/releases/" + SHA


def fixture():
    execution = {"path": "/fixture/executions", "device": 7, "inode": 11}
    resources = {"path": "/fixture/resources", "device": 7, "inode": 12}
    scratch = {"path": "/fixture/.tmp/expiring", "device": 7, "inode": 13}
    config = {
        "version": 1, "node_ref": "node-a", "worker": RELEASE + "/herder_process_worker",
        "execution_root": execution["path"],
        "resources": {"storage_id": "resources-a", "authority_node": "node-a",
                      "root": resources["path"], "schema": "resources-v1", "route": {"type": "local"}},
        "administrators": ["owner-a"], "remote_executors": [],
        "scratch_policy": {"version": 1, "policy_ref": "policy-a", "execution_store": execution,
                           "scratch_root": scratch, "minimum_available_bytes": 1,
                           "max_task_bytes": 10, "max_reserved_bytes": 20, "retention_hours": 24,
                           "marker_program": "/fixture/marker.py", "marker_sha256": "1" * 64},
    }
    profiles = [{"path": "/fixture/profile.json", "sha256": "2" * 64,
                 "principal": "owner-a", "node_ref": "node-a"}]
    runtime = {"version": 1, "source_sha": SHA, "worker": config["worker"],
               "worker_sha256": "3" * 64, "config": RELEASE + "/process-config.json",
               "config_sha256": "4" * 64, "owner_profiles": [{"path": p["path"], "sha256": p["sha256"]} for p in profiles],
               "root_identities": {"execution_root": execution, "resources_root": resources}}
    manifest = {"source_sha": SHA, "process_runtime": runtime}
    observations = {}
    for identity in (execution, resources, scratch):
        observations[identity["path"]] = {"kind": "directory", "canonical": identity["path"],
                                           "uid": 1000, "mode": 0o700, "empty": True,
                                           "device": identity["device"], "inode": identity["inode"]}
    for path, digest in ((runtime["worker"], runtime["worker_sha256"]),
                         (runtime["config"], runtime["config_sha256"]),
                         (profiles[0]["path"], profiles[0]["sha256"]),
                         (config["scratch_policy"]["marker_program"], "1" * 64)):
        observations[path] = {"kind": "file", "canonical": path, "uid": 1000,
                              "mode": 0o500, "sha256": digest}
    observations[execution["path"] + "/scratch-policy.json"] = {"kind": "missing"}
    observations[resources["path"] + "/storage.json"] = {
        "kind": "file", "canonical": resources["path"] + "/storage.json", "uid": 1000,
        "mode": 0o600, "json": {"schema": "resources-v1", "storage_id": "resources-a"}}
    observed_profile = observations[profiles[0]["path"]]
    observed_profile.update(device=7, inode=14, size=10, mtime_ns="1", ctime_ns="2")
    binding = {"path": profiles[0]["path"], "resolved_path": profiles[0]["path"], "links": [],
               **{k: observed_profile[k] for k in ("device", "inode", "uid", "mode", "size", "mtime_ns", "ctime_ns", "sha256")}}
    profiles[0]["binding"] = binding
    observed_profile["profile_binding"] = copy.deepcopy(binding)
    runtime["owner_profiles"] = [copy.deepcopy(binding)]
    return manifest, config, profiles, observations


class PairRules(unittest.TestCase):
    def test_absence_preserves_legacy(self):
        self.assertIsNone(pair.validate_pair({"source_sha": SHA}, RELEASE, None, [], {}, 1000))
        self.assertEqual(pair.command_prefix(None), "")

    def test_complete_pair_does_not_mutate_input(self):
        manifest, config, profiles, observed = fixture()
        saved = copy.deepcopy((manifest, config, profiles, observed))
        self.assertEqual(pair.validate_pair(manifest, RELEASE, config, profiles, observed, 1000), config)
        self.assertEqual((manifest, config, profiles, observed), saved)

    def test_a_binding_lasts_through_new_owners_inodes_and_times_only(self):
        link = {"path": "/a", "target": "/b", "device": 1, "inode": 2, "uid": 1000, "ctime_ns": "3"}
        binding = {**fixture()[2][0]["binding"], "links": [link]}
        moved = {**binding, "uid": 0, "device": 8, "inode": 99, "mtime_ns": "9", "ctime_ns": "9",
                 "links": [{**link, "device": 8, "inode": 9, "uid": 0, "ctime_ns": "9"}]}
        self.assertEqual(pair.lasting(binding), pair.lasting(moved))
        for change in ({"path": "/x"}, {"resolved_path": "/x"}, {"mode": 0o666}, {"size": 11}, {"sha256": "0" * 64},
                       {"links": []}, {"links": [{**link, "target": "/x"}]}):
            with self.subTest(change=change):
                self.assertNotEqual(pair.lasting(binding), pair.lasting({**binding, **change}))
        one = {"source_sha": SHA, "process_runtime": {"worker": "/w", "owner_profiles": [binding]}}
        self.assertTrue(pair.same_manifest(one, {**one, "process_runtime": {"worker": "/w", "owner_profiles": [moved]}}))
        self.assertFalse(pair.same_manifest(one, {**one, "process_runtime": {"worker": "/x", "owner_profiles": [binding]}}))
        self.assertTrue(pair.same_manifest({"source_sha": SHA}, {"source_sha": SHA}))
        self.assertFalse(pair.same_manifest(one, {"source_sha": SHA}))

    def test_rejects_pair_and_shape_drift(self):
        mutations = [
            lambda m, c, p, o: m["process_runtime"].pop("config_sha256"),
            lambda m, c, p, o: m["process_runtime"].update(source_sha="b" * 40),
            lambda m, c, p, o: m["process_runtime"].update(worker="/other/worker"),
            lambda m, c, p, o: c.update(worker="/other/worker"),
            lambda m, c, p, o: c.update(unrecognized=True),
            lambda m, c, p, o: c["scratch_policy"].update(unrecognized=True),
            lambda m, c, p, o: c["scratch_policy"].update(max_task_bytes=True),
            lambda m, c, p, o: c["scratch_policy"].update(max_task_bytes=21),
            lambda m, c, p, o: c["scratch_policy"].update(retention_hours=169),
            lambda m, c, p, o: c["scratch_policy"]["execution_store"].update(path="/other/store"),
            lambda m, c, p, o: c["scratch_policy"]["scratch_root"].update(path="/fixture/executions/.tmp/expiring"),
            lambda m, c, p, o: c.update(administrators=["untrusted"]),
            lambda m, c, p, o: p[0].update(node_ref="other-node"),
            lambda m, c, p, o: o[c["worker"]].update(sha256="9" * 64),
            lambda m, c, p, o: o[c["execution_root"]].update(inode=999),
            lambda m, c, p, o: o[c["execution_root"]].update(mode=0o777),
            lambda m, c, p, o: o[c["resources"]["root"] + "/storage.json"]["json"].update(storage_id="foreign"),
            lambda m, c, p, o: o[c["execution_root"]].update(empty=False),
            lambda m, c, p, o: m["process_runtime"]["owner_profiles"][0].update(resolved_path="/foreign/profile"),
            lambda m, c, p, o: o[p[0]["path"]].update(inode=999),
        ]
        for mutate in mutations:
            with self.subTest(mutation=mutate.__code__.co_firstlineno):
                m, c, p, o = fixture(); mutate(m, c, p, o)
                with self.assertRaises(ValueError):
                    pair.validate_pair(m, RELEASE, c, p, o, 1000)

    def test_existing_policy_is_immutable(self):
        m, c, p, o = fixture()
        path = c["execution_root"] + "/scratch-policy.json"
        o[path] = {"kind": "file", "canonical": path, "uid": 1000, "mode": 0o600,
                   "json": copy.deepcopy(c["scratch_policy"])}
        pair.validate_pair(m, RELEASE, c, p, o, 1000)
        o[path]["json"]["max_task_bytes"] -= 1
        with self.assertRaises(ValueError):
            pair.validate_pair(m, RELEASE, c, p, o, 1000)
        o[path]["json"] = dict(c["scratch_policy"], version=True)
        with self.assertRaises(ValueError): pair.validate_pair(m, RELEASE, c, p, o, 1000)

    def test_existing_execution_node_and_public_settings_are_preserved(self):
        m, c, p, o = fixture()
        path = c["execution_root"] + "/store.json"
        o[path] = {"kind": "file", "canonical": path, "uid": 1000, "mode": 0o600,
                   "json": {"schema_version": 1, "node_ref": c["node_ref"]}}
        o[c["execution_root"]]["empty"] = False
        pair.validate_pair(m, RELEASE, c, p, o, 1000)
        o[path]["json"]["node_ref"] = "foreign"
        with self.assertRaises(ValueError): pair.validate_pair(m, RELEASE, c, p, o, 1000)
        for invalid_schema in (True, 1.0):
            o[path]["json"] = {"schema_version": invalid_schema, "node_ref": c["node_ref"]}
            with self.subTest(schema=invalid_schema), self.assertRaises(ValueError):
                pair.validate_pair(m, RELEASE, c, p, o, 1000)
        launch = {"port": 18787, "profiles": ["/p"], "auth_config": "/auth", "web_root": "/web",
                  "public_origin": "https://example.test", "process_config": None}
        pair.preserve_launch_settings(launch, dict(launch, process_config="/paired"))
        for key in ("port", "profiles", "auth_config", "web_root", "public_origin"):
            with self.subTest(field=key), self.assertRaises(ValueError):
                pair.preserve_launch_settings(launch, dict(launch, **{key: "changed"}))

    def test_runner_profile_swap_is_the_only_allowed_profile_change(self):
        a, b = "a" * 64, "b" * 64
        base = "/auth/profile-chatgpt-maha-srv-"
        other = "/auth/profile-opencode-production.json"
        self.assertTrue(pair.only_runner_profile_swap([other, base + a + ".json"], [other, base + b + ".json"]))
        self.assertTrue(pair.only_runner_profile_swap([other], [other]))
        self.assertFalse(pair.only_runner_profile_swap([other], ["/auth/profile-other.json"]))
        self.assertFalse(pair.only_runner_profile_swap([base + a + ".json"], ["/auth/profile-chatgpt-pro100-srv-" + b + ".json"]))
        self.assertFalse(pair.only_runner_profile_swap([other], [other, other]))

    def test_explicitly_named_profiles_may_only_be_appended(self):
        a, b = "a" * 64, "b" * 64
        base = "/auth/profile-chatgpt-maha-srv-"
        other, claude = "/auth/profile-opencode-production.json", "/auth/profile-claude-web.json"
        prev = [other, base + a + ".json"]
        launch = {"port": 18787, "profiles": prev, "auth_config": None, "web_root": "/web",
                  "public_origin": "https://example.test", "process_config": None}
        grown = dict(launch, profiles=[other, base + b + ".json", claude], process_config="/paired")
        # Without the explicit flag the growth stays refused (the old guard is unchanged).
        with self.assertRaises(ValueError): pair.preserve_launch_settings(launch, grown)
        pair.preserve_launch_settings(launch, grown, added=[claude])
        # Appending is also fine with no runner swap at all.
        pair.preserve_launch_settings(launch, dict(launch, profiles=prev + [claude]), added=[claude])
        refused = {
            "not named": (dict(launch, profiles=prev + [claude]), ["/auth/other.json"]),
            "inserted in front": (dict(launch, profiles=[claude] + prev), [claude]),
            "inserted in the middle": (dict(launch, profiles=[other, claude, prev[1]]), [claude]),
            "dropped existing": (dict(launch, profiles=[claude]), [claude]),
            "replaced other profile": (dict(launch, profiles=["/auth/x.json", prev[1], claude]), [claude]),
            "duplicate of existing": (dict(launch, profiles=prev + [other]), [other]),
            "extra unnamed tail": (dict(launch, profiles=prev + [claude, "/auth/y.json"]), [claude]),
            "relative path": (dict(launch, profiles=prev + ["rel.json"]), ["rel.json"]),
        }
        for name, (selected, added) in refused.items():
            with self.subTest(name), self.assertRaises(ValueError):
                pair.preserve_launch_settings(launch, selected, added=added)
        # The other launch settings stay frozen even while a profile is added.
        with self.assertRaises(ValueError):
            pair.preserve_launch_settings(launch, dict(grown, port=1), added=[claude])

    def test_a_runner_profile_may_be_named_too(self):
        old, new = ["/auth/profile-chatgpt-maha-srv-" + c * 64 + ".json" for c in "ab"]
        swap = pair.ProfileSwap(old, new, True, True)
        self.assertTrue(pair.swapped_profiles_only([old], [new], [swap]))
        self.assertFalse(pair.swapped_profiles_only([old], [new], [swap._replace(same_instance=False)]))

    def test_only_the_named_profile_may_leave_the_start(self):
        a, b, c, b2 = "/auth/a.json", "/auth/b.json", "/auth/c.json", "/auth/b2.json"
        launch = {"port": 18787, "profiles": [a, b, c], "auth_config": None, "web_root": "/web",
                  "public_origin": "https://example.test", "process_config": None}
        swap = pair.ProfileSwap(b, b2, True, True)
        for name, selected, dropped, swaps, good in (
                ("named", [a, b], [c], [], True),
                ("named, beside a swap", [a, b2], [c], [swap], True),
                ("not named", [a, b], [], [], False),
                ("another one is missing", [a, c], [c], [], False),
                ("named but kept", [a, b, c], [c], [], False),
                ("never there", [a, b, c], ["/auth/x.json"], [], False),
                ("named twice", [a, b], [c, c], [], False)):
            with self.subTest(name):
                change = dict(launch, profiles=selected)
                if good:
                    pair.preserve_launch_settings(launch, change, swaps=swaps, dropped=dropped)
                else:
                    with self.assertRaisesRegex(ValueError, "public_configuration_changed"):
                        pair.preserve_launch_settings(launch, change, swaps=swaps, dropped=dropped)

    def test_named_profile_swap_replaces_exactly_the_named_pair(self):
        h = "c" * 64
        other = "/auth/profile-opencode-production.json"
        old, new = "/auth/profile-process-leases-aaaa.json", "/auth/profile-zcode-local-" + h + ".json"
        launch = {"port": 18787, "profiles": [other, old], "auth_config": None, "web_root": "/web",
                  "public_origin": "https://example.test", "process_config": None}
        swapped = dict(launch, profiles=[other, new], process_config="/paired")
        ok = pair.ProfileSwap(old, new, name_matches_content=True, same_instance=True)
        # Without the flag the replacement stays refused: the old guard is unchanged.
        with self.assertRaises(ValueError): pair.preserve_launch_settings(launch, swapped)
        pair.preserve_launch_settings(launch, swapped, swaps=[ok])
        refused = {
            "name does not match content": (swapped, [pair.ProfileSwap(old, new, False, True)]),
            "other instance": (swapped, [pair.ProfileSwap(old, new, True, False)]),
            "named pair not in the launch": (dict(swapped, profiles=[other, "/auth/x.json"]), [ok]),
            "pair named but not applied": (dict(launch, process_config="/paired"), [ok]),
            "other profile replaced too": (dict(swapped, profiles=["/auth/y.json", new]), [ok]),
            "dropped profile": (dict(swapped, profiles=[new]), [ok]),
            "appended profile": (dict(swapped, profiles=[other, new, "/auth/z.json"]), [ok]),
            "settings changed": (dict(swapped, port=1), [ok]),
        }
        for name, (selected, swaps) in refused.items():
            with self.subTest(name), self.assertRaises(ValueError):
                pair.preserve_launch_settings(launch, selected, swaps=swaps)
        # A swap cannot be combined with appending.
        with self.assertRaises(ValueError):
            pair.preserve_launch_settings(launch, dict(swapped, profiles=[other, new, "/auth/z.json"]),
                                          added=["/auth/z.json"], swaps=[ok])

    def test_swap_argument_is_old_equals_new_absolute_and_distinct(self):
        self.assertEqual(pair.parse_swaps(["/a/old.json=/a/new.json"]), [("/a/old.json", "/a/new.json")])
        for bad in ("/a/old.json", "rel.json=/a/new.json", "/a/old.json=rel.json", "/a/x.json=/a/x.json", "="):
            with self.subTest(bad), self.assertRaises(ValueError):
                pair.parse_swaps([bad])
        with self.assertRaises(ValueError):
            pair.parse_swaps(["/a/o.json=/a/n.json", "/a/o.json=/a/m.json"])

    def test_resource_authority_requires_its_preexisting_marker(self):
        m, c, p, o = fixture()
        o[c["resources"]["root"] + "/storage.json"] = {"kind": "missing"}
        o[c["resources"]["root"]]["empty"] = True
        with self.assertRaisesRegex(ValueError, "resource_authority_unprovisioned"):
            pair.validate_pair(m, RELEASE, c, p, o, 1000)

    def test_authority_transition_and_explicit_restore(self):
        _, c, _, _ = fixture()
        pair.preserve_authority(None, c)
        moved_worker = dict(c, worker="/new/release/herder_process_worker")
        pair.preserve_authority(c, moved_worker)
        prior = dict(c); prior.pop("scratch_policy")
        pair.preserve_authority(prior, c)
        for bad in (None, dict(c, execution_root="/another/store"), dict(c, administrators=["other"])):
            with self.assertRaises(ValueError): pair.preserve_authority(c, bad)
        pair.preserve_authority(c, None, restoring=True)

    def test_typed_launch_and_legacy_snapshot(self):
        m, _, _, _ = fixture(); runtime = m["process_runtime"]
        binary = RELEASE + "/herder-http"
        suffix = " --listen 127.0.0.1:18787 --trusted-owner-profile /fixture/profile.json --web-root /web --public-origin https://example.test\n"
        old = ("[Service]\nExecStartPre=\nExecStart=\nExecStart=" + binary + suffix).encode()
        parsed = pair.parse_launch(old, binary)
        self.assertIsNone(parsed["process_config"])
        self.assertEqual(parsed["profiles"], ["/fixture/profile.json"])
        new = old.replace(("ExecStart=" + binary).encode(), ("ExecStart=" + pair.command_prefix(runtime) + binary).encode())
        selected = pair.parse_launch(new, binary)
        pair.validate_launch_selection(runtime, selected)
        with self.assertRaises(ValueError): pair.validate_launch_selection(None, selected)
        wrong = dict(selected, process_config="/other/config.json")
        with self.assertRaises(ValueError): pair.validate_launch_selection(runtime, wrong)
        with self.assertRaises(ValueError): pair.parse_launch(new + b"Environment=OTHER=value\n", binary)
        self.assertEqual(parsed["port"], selected["port"])


if __name__ == "__main__":
    unittest.main()
