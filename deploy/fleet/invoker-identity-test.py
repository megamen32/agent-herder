import importlib.util
import json
from argparse import Namespace
from pathlib import Path
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("invoker_identity", ROOT / "deploy/fleet/invoker_identity.py")
i = importlib.util.module_from_spec(spec)
spec.loader.exec_module(i)


def proc_table():
    # pid -> (ppid, comm, args)
    return {
        500: (400, "python3", "python3 deploy/fleet/rollout-rust-http.py --apply --token SECRET123"),
        400: (300, "bash", "/bin/bash -c cd work && python3 deploy/fleet/dev-release.py promote"),
        300: (200, "codex", "codex exec --model x"),
        200: (1, "sshd", "sshd: roomhacker@notty"),
        1: (0, "systemd", "/sbin/init"),
    }


class Chain(unittest.TestCase):
    def test_chain_walks_to_the_root_oldest_last_and_drops_arguments_after_the_command(self):
        table = proc_table()
        chain = i.chain_from(lambda pid: table.get(pid), 500, depth=12)
        self.assertEqual([c["pid"] for c in chain], [500, 400, 300, 200, 1])
        self.assertEqual(chain[2]["comm"], "codex")
        self.assertNotIn("SECRET123", json.dumps(chain))

    def test_chain_stops_at_the_depth_limit_and_at_unknown_processes(self):
        table = proc_table()
        self.assertEqual(len(i.chain_from(table.get, 500, depth=2)), 2)
        self.assertEqual([c["pid"] for c in i.chain_from(lambda p: None, 500, depth=5)], [])


class Identity(unittest.TestCase):
    def test_only_allowlisted_session_markers_are_kept_and_no_secret_leaks(self):
        env = {"CODEX_THREAD_ID": "019a-abc", "HERDER_SESSION": "sess-1", "SSH_CLIENT": "192.168.2.5 5022 22",
               "OPENAI_API_KEY": "sk-secret", "TOKEN": "t", "PATH": "/bin"}
        who = i.identity(env, i.chain_from(proc_table().get, 500, 12), user="roomhacker", cwd="/work")
        self.assertEqual(who["session"], {"CODEX_THREAD_ID": "019a-abc", "HERDER_SESSION": "sess-1"})
        self.assertEqual(who["ssh_client"], "192.168.2.5")
        self.assertEqual((who["user"], who["cwd"]), ("roomhacker", "/work"))
        self.assertNotIn("sk-secret", json.dumps(who))
        self.assertEqual(who["agent"], "codex")

    def test_agent_is_unknown_when_no_known_harness_is_in_the_chain(self):
        table = {10: (1, "python3", "python3 x"), 1: (0, "systemd", "init")}
        who = i.identity({}, i.chain_from(table.get, 10, 12), user="u", cwd="/")
        self.assertEqual(who["agent"], "unknown")


class Holder(unittest.TestCase):
    marker = {"pid": 777, "sha": "a" * 40, "started": "2026-12-19T05:00:00Z",
              "invoker": {"agent": "codex", "session": {"CODEX_THREAD_ID": "t1"}, "user": "roomhacker", "cwd": "/w"}}

    def test_a_live_foreign_marker_is_a_loud_warning_that_names_who(self):
        text = i.holder_warning(self.marker, alive=True, my_pid=100)
        self.assertIn("codex", text)
        self.assertIn("t1", text)
        self.assertIn("777", text)

    def test_own_dead_or_missing_markers_are_silent(self):
        self.assertIsNone(i.holder_warning(self.marker, alive=False, my_pid=100))
        self.assertIsNone(i.holder_warning(self.marker, alive=True, my_pid=777))
        self.assertIsNone(i.holder_warning(None, alive=True, my_pid=100))


class Begin(unittest.TestCase):
    def test_begin_records_the_invoker_beside_the_receipt_and_warns_about_a_live_foreign_marker(self):
        with tempfile.TemporaryDirectory() as tmp:
            catalog, state = Path(tmp) / "fleet", Path(tmp) / "state"
            catalog.mkdir()
            state.mkdir()
            (state / "rollout-active-u.service.json").write_text(json.dumps(Holder.marker))
            warnings = []
            args = Namespace(sha="b" * 40, previous_sha="a" * 40, unit="u.service")
            out = i.begin(catalog, args, state_dir=state, environ={"CODEX_THREAD_ID": "mine"}, pid=100,
                          read_proc=proc_table().get, alive=lambda pid: pid == 777, warn=warnings.append,
                          user="roomhacker", cwd="/w", now=lambda: "2026-12-19T05:10:00Z")
            self.assertEqual(out, catalog)
            self.assertEqual(len(warnings), 1)
            sidecar = json.loads((catalog / "ci-receipts" / f"{'b' * 40}.invoker.json").read_text())
            self.assertEqual(sidecar[-1]["invoker"]["session"], {"CODEX_THREAD_ID": "mine"})
            marker = json.loads((state / "rollout-active-u.service.json").read_text())
            self.assertEqual(marker["pid"], 100)

    def test_a_failure_to_record_only_warns(self):
        warnings = []
        out = i.begin(Path("/nonexistent/fleet"), Namespace(sha="c" * 40, previous_sha="a" * 40, unit="u.service"),
                      state_dir=Path("/nonexistent/state"), environ={}, pid=1, read_proc=lambda p: None,
                      alive=lambda p: False, warn=warnings.append, user="u", cwd="/", now=lambda: "t")
        self.assertEqual(out, Path("/nonexistent/fleet"))
        self.assertTrue(warnings)


if __name__ == "__main__":
    unittest.main()
