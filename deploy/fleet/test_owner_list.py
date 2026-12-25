"""Owner list: pure decision tables, then one flow with a fake herder that writes the real status file."""
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import adapter_refresh as refresh
import owner_list as lists


def profile(instance, executable, **extra):
    return json.dumps({"owner": {"kind": "chatgpt", "instance": instance, "executable": executable, **extra},
                       "generation": "pinned"}).encode()


class ListRules(unittest.TestCase):
    def test_parse_accepts_only_version_one_with_absolute_paths(self):
        for data, expected in [(b'{"version":1,"profiles":[]}', []),
                               (b'{"version":1,"profiles":["/a.json"]}', ["/a.json"])]:
            with self.subTest(data=data):
                self.assertEqual(lists.parse_list(data), expected)
        for data in [b'not json', b'{"version":2,"profiles":[]}', b'{"version":1,"profiles":["a.json"]}',
                     b'{"version":1}', b'{"version":1,"profiles":[],"extra":1}', b'[]']:
            with self.subTest(data=data), self.assertRaisesRegex(ValueError, 'owner_list_invalid'):
                lists.parse_list(data)

    def test_render_round_trips_through_parse(self):
        self.assertEqual(lists.parse_list(lists.render_list(["/x/a.json", "/y/b.json"])), ["/x/a.json", "/y/b.json"])
        self.assertEqual(lists.render_list([]), b'{"version":1,"profiles":[]}\n')

    def test_flag_value_refuses_repeated_or_dangling_flag(self):
        flag = lists.FLAG
        cases = [(["herder", "--listen", "x"], None), (["h", flag, "/l.json"], "/l.json"),
                 (["h", flag], "error"), (["h", flag, "/a", flag, "/b"], "error")]
        for tokens, expected in cases:
            with self.subTest(tokens=tokens):
                if expected == "error":
                    with self.assertRaisesRegex(ValueError, "owner_list_flag_invalid"):
                        lists.flag_value(tokens)
                else:
                    self.assertEqual(lists.flag_value(tokens), expected)

    def test_list_path_for_introduces_only_when_nothing_is_read_yet(self):
        cases = [(None, None, (None, False)), (None, "/l.json", ("/l.json", True)),
                 ("/l.json", None, ("/l.json", False)), ("/l.json", "/l.json", ("/l.json", False))]
        for live, requested, expected in cases:
            with self.subTest(live=live, requested=requested):
                self.assertEqual(lists.list_path_for(live, requested), expected)
        with self.assertRaisesRegex(ValueError, "differs"):
            lists.list_path_for("/l.json", "/other.json")
        with self.assertRaisesRegex(ValueError, "owner_list_path_invalid"):
            lists.list_path_for(None, "relative.json")

    def test_merge_replaces_in_place_and_appends_listed_in_order(self):
        names = {"/a": "a", "/b": "b", "/c": "c", "/a2": "a", "/d": "d", "/bb": "b"}
        cases = [
            (["/a", "/b"], [], ["/a", "/b"]),
            (["/a", "/b"], ["/b2"], ["/a", "/b2"]),
            (["/a"], ["/c", "/b"], ["/a", "/c", "/b"]),
            ([], ["/a", "/a2"], ["/a"]),
            (["/a"], ["/a2", "/d"], ["/a2", "/d"]),
        ]
        names.update({"/b2": "b"})
        for base, listed, expected in cases:
            with self.subTest(base=base, listed=listed):
                self.assertEqual(lists.merge(base, listed, names), expected)

    def test_replace_instances_moves_named_instances_in_place_or_appends(self):
        names = {"/old-a": "a", "/keep": "k", "/old-b": "b"}
        cases = [
            (["/old-a", "/keep"], {"a": "/new-a"}, ["/new-a", "/keep"]),
            (["/keep"], {"a": "/new-a"}, ["/keep", "/new-a"]),
            (["/old-a", "/old-b"], {"b": "/new-b", "a": "/new-a"}, ["/new-a", "/new-b"]),
            ([], {}, []),
        ]
        names.update({"/new-a": "a", "/new-b": "b"})
        for listed, replacement, expected in cases:
            with self.subTest(listed=listed, replacement=replacement):
                self.assertEqual(lists.replace_instances(listed, names, replacement), expected)

    def test_promotion_drops_listed_instances_and_composes_args(self):
        names = {"/args-m": "m", "/args-p": "p", "/list-m": "m", "/list-x": "x", "/snap-m": "m", "/snap-q": "q"}
        self.assertEqual(lists.without_instances(["/list-m", "/list-x"], names, {"m"}), ["/list-x"])
        self.assertEqual(lists.without_instances(["/list-x"], names, set()), ["/list-x"])
        cases = [
            (["/args-m", "/args-p"], {"m": "/snap-m"}, ["/snap-m", "/args-p"]),
            (["/args-p"], {"m": "/snap-m"}, ["/args-p", "/snap-m"]),
            (["/args-p"], {}, ["/args-p"]),
        ]
        for live, targets, expected in cases:
            with self.subTest(live=live, targets=targets):
                self.assertEqual(lists.compose_args(live, names, targets), expected)

    def test_backups_keep_the_newest_twenty(self):
        stamps = [f"20261225T0000{n:02d}Z" for n in range(22)]
        names = [f"list.json.{s}.bak" for s in stamps] + ["list.json", "list.json.lock"]
        self.assertEqual(lists.backups_to_prune(names), [f"list.json.{s}.bak" for s in stamps[:2]])
        self.assertEqual(lists.backups_to_prune(names[:5]), [])
        self.assertEqual(lists.backups_to_prune(names, keep=0), [])

    def test_status_verdict_table(self):
        expected = {"a": "/new", "b": "/new"}
        row = lambda state, exe="/new", reason=None: {"state": state, "executable": exe, "at_ms": 5,
                                                     **({"reason": reason} if reason else {})}
        cases = [
            ({"a": row("current"), "b": row("current")}, "done", None),
            ({"a": row("current"), "b": row("updating")}, "wait", None),
            ({"a": row("current", "/old"), "b": row("current")}, "wait", None),
            ({"a": row("current")}, "wait", None),
            ({"a": row("failed", reason="boom"), "b": row("current")}, "failed", "a: failed: boom"),
            ({"a": row("current"), "b": row("needs_restart", reason="lease")}, "failed", "b: needs_restart: lease"),
            ({"a": row("current"), "b": row("needs_restart")}, "failed", "b: needs_restart"),
            ({"c": row("failed")}, "wait", None),
        ]
        for rows, verdict, reason in cases:
            with self.subTest(rows=rows):
                self.assertEqual(lists.status_verdict(rows, expected), (verdict, reason))
        stale = {"a": {"state": "failed", "executable": "/new", "at_ms": 100, "reason": "old"}, "b": row("current")}
        self.assertEqual(lists.status_verdict(stale, expected, 100), ("wait", None))
        self.assertEqual(lists.status_verdict(stale, expected, 99)[0], "failed")
        self.assertEqual(lists.status_verdict({}, {}), ("done", None))
        for reason, verdict in [("denied", "failed"), (lists.GATE_BUSY, "wait")]:
            rows = lists.parse_status(json.dumps({"instances": [], "unread": [{"profile": "/l/a.json", "reason": reason}]}).encode())
            self.assertEqual(lists.status_verdict(rows, {"a": "/new"}, 0, ("/l/a.json",))[0], verdict)
            self.assertEqual(lists.status_verdict(rows, {"a": "/new"}, 0, ("/l/other.json",))[0], "wait")

    def test_parse_status_keys_rows_by_instance(self):
        raw = b'{"version":1,"instances":[{"instance":"a","executable":"/r","state":"current","at_ms":1}]}'
        self.assertEqual(lists.parse_status(raw)["a"]["state"], "current")


class AdapterRules(unittest.TestCase):
    def test_owner_fields_and_retarget_change_only_the_executable(self):
        data = profile("a", "/old", note="kept")
        fields = refresh.owner_fields(data)
        self.assertEqual(fields, {"instance": "a", "executable": "/old", "ahap": False})
        self.assertTrue(refresh.owner_fields(profile("a", "/old", ahap_script="/x"))["ahap"])
        new = json.loads(refresh.retarget(data, "/new"))
        self.assertEqual(new, {"owner": {"kind": "chatgpt", "instance": "a", "executable": "/new", "note": "kept"},
                               "generation": "pinned"})
        for bad in (b'[]', b'{"owner": 1}', b'{"owner": {"executable": "/x"}}'):
            with self.subTest(bad=bad), self.assertRaisesRegex(ValueError, "owner_profile_invalid"):
                refresh.owner_fields(bad)

    def test_snapshot_name_is_content_addressed(self):
        data = b'{"owner":{"instance":"a"}}'
        name = refresh.snapshot_name("a", data)
        self.assertEqual(name, f"profile-a-{hashlib.sha256(data).hexdigest()}.json")
        self.assertNotEqual(name, refresh.snapshot_name("a", data + b" "))

    def test_select_instances_table(self):
        served = [("a", "/r/herder_native_stdio", False), ("b", "/r/herder_native_stdio", True),
                  ("c", "/r/other", False), ("d", "/r/herder_native_stdio", False)]
        runner_of = {"a": "swappable", "b": "swappable", "c": "swappable", "d": "leased"}
        cases = [
            (None, ["a"]),
            (["a"], ["a"]),
            (["a", "a"], ["a"]),
        ]
        for requested, expected in cases:
            with self.subTest(requested=requested):
                self.assertEqual(refresh.select_instances(served, runner_of, "herder_native_stdio", requested), expected)
        for requested, message in [(["zz"], "instance_not_served"), (["b"], "instance_has_ahap_script"),
                                   (["d"], "instance_needs_restart: d: runner is leased")]:
            with self.subTest(requested=requested), self.assertRaisesRegex(ValueError, message):
                refresh.select_instances(served, runner_of, "herder_native_stdio", requested)

    def test_add_plan_refuses_an_instance_served_by_another_path(self):
        self.assertEqual(refresh.add_plan(["/l/a.json"], {"a": "/l/a.json"}, "/l/a.json", "a"), None)
        self.assertEqual(refresh.add_plan([], {}, "/n.json", "n"), ["/n.json"])
        self.assertEqual(refresh.add_plan(["/x.json"], {"b": "/x.json"}, "/n.json", "n"), ["/x.json", "/n.json"])
        with self.assertRaisesRegex(ValueError, "instance_served_by_other_path"):
            refresh.add_plan([], {"a": "/other.json"}, "/a.json", "a")

    def test_verify_children_table(self):
        children = {"a": (43, "new"), "b": (44, "old")}
        cases = [
            (42, 42, children, {"a": "new"}, True, None),
            (42, 99, children, {"a": "new"}, True, "herder MainPID changed"),
            (42, 42, children, {"a": "new", "b": "new"}, True, "b: runner sha256 differs"),
            (42, 42, children, {"c": "new"}, True, "c: no live runner child"),
            (42, 42, children, {"c": "new"}, False, None),
            (42, 42, {}, {}, True, None),
        ]
        for before, now, live, expected, required, reason in cases:
            with self.subTest(expected=expected, required=required):
                self.assertEqual(refresh.verify_children(before, now, live, expected, required), reason)

    def test_rollback_expected_names_only_the_instances_that_differ(self):
        self.assertEqual(refresh.rollback_expected({"a": "/o", "b": "/n"}, {"a": "/n", "b": "/n", "c": "/c"}),
                         {"a": "/n", "c": "/c"})
        self.assertEqual(refresh.rollback_expected({}, {}), {})


class HerderStatusFlow(unittest.TestCase):
    """Fake herder: after every wait tick it writes <list>.status.json from the list it finds on disk."""

    def setUp(self):
        patcher = patch.object(refresh.runners, "trusted")
        patcher.start()
        self.addCleanup(patcher.stop)
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name).resolve()
        for name, body in (("old", b"old runner"), ("new", b"new runner")):
            (self.root / name).mkdir()
            (self.root / name / "herder_native_stdio").write_bytes(body)
        self.old = self.root / "old" / "herder_native_stdio"
        self.new = self.root / "new" / "herder_native_stdio"
        self.new_sha = hashlib.sha256(b"new runner").hexdigest()
        self.arg = self.root / "arg.json"
        self.arg.write_bytes(profile("b", str(self.old)))
        self.listed = self.root / "a.json"
        self.listed.write_bytes(profile("a", str(self.old)))
        self.list_path = self.root / "owners.json"
        self.list_path.write_bytes(lists.render_list([str(self.listed)]))
        self.original = self.list_path.read_bytes()
        self.policy = "ok"
        self.clock = [0.0]
        self.tick(0)

    def herder_args(self):
        return ["herder", "--trusted-owner-profile", str(self.arg), "--owner-profile-list",
                str(self.list_path), "--listen", "127.0.0.1:1"]

    def effective(self):
        docs = {p: json.loads(Path(p).read_bytes()) for p in [str(self.arg), *lists.parse_list(self.list_path.read_bytes())]}
        instance_of = {p: d["owner"]["instance"] for p, d in docs.items()}
        return lists.merge([str(self.arg)], lists.parse_list(self.list_path.read_bytes()), instance_of), docs

    def tick(self, seconds):
        self.clock[0] += seconds
        effective, docs = self.effective()
        rows = []
        for path in effective:
            executable = docs[path]["owner"]["executable"]
            state, reason = "current", None
            if executable == str(self.new) and self.policy == "fail":
                state, reason = "failed", "boom"
            elif executable == str(self.new) and self.policy == "hang":
                state = "updating"
            rows.append({"instance": docs[path]["owner"]["instance"], "executable": executable, "state": state,
                         "runner": "swappable", **({"reason": reason} if reason else {}), "at_ms": 1_000_000 + int(self.clock[0] * 1000)})
        status = self.list_path.with_name(self.list_path.name + ".status.json")
        lists.write_private(status, json.dumps({"version": 1, "instances": rows}).encode())

    def env(self):
        def children(pid):
            effective, docs = self.effective()
            return {docs[p]["owner"]["instance"]: (43, refresh.file_digest(Path(docs[p]["owner"]["executable"])))
                    for p in effective}
        return refresh.Env(main_pid=lambda unit: 42, tokens=lambda pid: self.herder_args(), children=children,
                           read_status=refresh.real_read_status, sleep=self.tick, now=lambda: self.clock[0],
                           wall_ms=lambda: 1_000_000 + int(self.clock[0] * 1000),
                           stamp=lambda: "20261225T000000Z")

    def test_dry_plan_changes_nothing(self):
        result = refresh.update(self.env(), "unit", self.new, self.new_sha, None, False, 30, False)
        self.assertEqual(result["state"], "planned")
        self.assertEqual(set(result["instances"]), {"a", "b"})
        self.assertEqual(self.list_path.read_bytes(), self.original)
        self.assertEqual(sorted(p.name for p in self.root.iterdir() if p.name.startswith("profile-")), [])

    def test_success_switches_both_instances_and_keeps_a_backup(self):
        result = refresh.update(self.env(), "unit", self.new, self.new_sha, None, True, 30, False)
        self.assertEqual(result["state"], "completed")
        self.assertEqual(result["mainpid"], 42)
        effective, docs = self.effective()
        self.assertEqual({docs[p]["owner"]["executable"] for p in effective}, {str(self.new)})
        backup = Path(result["backup"])
        self.assertEqual(backup.read_bytes(), self.original)
        self.assertEqual(backup.name, "owners.json.20261225T000000Z.bak")
        self.assertIn("rollback --to", result["rollback"])
        self.assertEqual(self.list_path.read_bytes() != self.original, True)

    def test_failed_instance_restores_the_previous_list(self):
        self.policy = "fail"
        result = refresh.update(self.env(), "unit", self.new, self.new_sha, None, True, 30, False)
        self.assertEqual(result["state"], "restored")
        self.assertIn("failed", result["reason"])
        self.assertEqual(self.list_path.read_bytes(), self.original)

    def test_timeout_restores_the_previous_list(self):
        self.policy = "hang"
        result = refresh.update(self.env(), "unit", self.new, self.new_sha, None, True, 5, False)
        self.assertEqual(result["state"], "restored")
        self.assertEqual(self.list_path.read_bytes(), self.original)

    def test_keep_on_failure_leaves_the_new_list_in_place(self):
        self.policy = "fail"
        result = refresh.update(self.env(), "unit", self.new, self.new_sha, None, True, 30, True)
        self.assertEqual(result["state"], "failed_kept")
        self.assertNotEqual(self.list_path.read_bytes(), self.original)

    def test_a_list_changed_after_the_plan_was_made_is_left_alone(self):
        env = self.env()
        other = lists.render_list([])

        def status(path):
            self.list_path.write_bytes(other)
            return refresh.real_read_status(path)

        env = refresh.Env(**{**env.__dict__, "read_status": status})
        with self.assertRaisesRegex(ValueError, "owner_list_changed"):
            refresh.update(env, "unit", self.new, self.new_sha, None, True, 30, False)
        self.assertEqual(self.list_path.read_bytes(), other)

    def test_refuses_a_herder_without_the_list_flag(self):
        env = self.env()
        env = refresh.Env(**{**env.__dict__, "tokens": lambda pid: ["herder", "--listen", "x"]})
        with self.assertRaisesRegex(ValueError, "no --owner-profile-list"):
            refresh.update(env, "unit", self.new, self.new_sha, None, True, 30, False)

    def test_add_publishes_a_new_instance_and_refuses_a_second_path_for_a_served_one(self):
        extra = self.root / "c.json"
        extra.write_bytes(profile("c", str(self.old)))
        result = refresh.add(self.env(), "unit", extra, True, 30, False)
        self.assertEqual(result["state"], "completed")
        self.assertEqual(lists.parse_list(self.list_path.read_bytes())[-1], str(extra))
        duplicate = self.root / "dup.json"
        duplicate.write_bytes(profile("a", str(self.old)))
        with self.assertRaisesRegex(ValueError, "instance_served_by_other_path"):
            refresh.add(self.env(), "unit", duplicate, True, 30, False)

    def linked_profile(self):
        """An argument profile named through a symlinked directory, as on server-100."""
        real = self.root / "real"
        real.mkdir(mode=0o700)
        self.arg = real / "arg.json"
        self.arg.write_bytes(profile("b", str(self.old)))
        self.arg.chmod(0o600)
        link = self.root / "link"
        link.symlink_to(real)
        return link / "arg.json"

    def test_a_profile_that_is_a_link_itself_is_refused_as_herder_refuses_it(self):
        real = self.root / "real"
        real.mkdir(mode=0o700)
        (real / "arg.json").write_bytes(profile("b", str(self.old)))
        (real / "link.json").symlink_to(real / "arg.json")

        def trusted(path, private=False):
            if path.resolve(strict=True) != path:
                raise ValueError(f"noncanonical path: {path}")

        with patch.object(refresh.runners, "trusted", trusted):
            self.assertTrue(refresh.read_served(real / "arg.json"))
            with self.assertRaisesRegex(ValueError, "noncanonical"):
                refresh.read_served(real / "link.json")

    def test_an_argument_profile_behind_a_symlink_does_not_stop_the_update(self):
        self.arg = self.linked_profile()
        checked = []

        def trusted(path, private=False):
            if path.resolve(strict=True) != path:
                raise ValueError(f"noncanonical path: {path}")
            checked.append(path)

        with patch.object(refresh.runners, "trusted", trusted):
            result = refresh.update(self.env(), "unit", self.new, self.new_sha, None, True, 30, False)
        self.assertEqual(result["state"], "completed")
        # The file behind the link is still checked, before and after the write.
        self.assertIn(self.root / "real" / "arg.json", checked)
        # herder opens a profile only when its directory is literally the one of `database` and `gate`
        # (open_profile in scoped_profile/launch.rs), so the new profile keeps the name through the link.
        new = next(p for p in lists.parse_list(self.list_path.read_bytes()) if "profile-b-" in p)
        self.assertEqual(Path(new).parent, self.arg.parent)
        self.assertIn(Path(new).resolve(), checked)


if __name__ == "__main__":
    unittest.main()
