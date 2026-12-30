"""A test database must end with the run that started it, however that ends."""
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest

import pg_virtualenv_guard as guard

COMMAND = str(Path(__file__).with_name("pg_virtualenv_guard.py"))


class Decisions(unittest.TestCase):
    def test_the_folder_of_a_server_comes_from_its_arguments(self):
        own = ["/usr/lib/postgresql/18/bin/postgres", "-D", "/tmp/pg_virtualenv.aB3xY9/data/18/regress"]
        self.assertEqual(guard.run_folder(own), "/tmp/pg_virtualenv.aB3xY9")
        self.assertIsNone(guard.run_folder(["postgres", "-D", "/var/lib/postgresql/18/main"]))
        self.assertIsNone(guard.run_folder(["vim", "/tmp/pg_virtualenv.aB3xY9/log"]))
        self.assertIsNone(guard.run_folder(["postgres", "-D"]))

    def test_descendants_are_found_through_every_level(self):
        parents = {2: 1, 3: 2, 4: 3, 9: 8}
        self.assertEqual(guard.descendants(parents, 1), {2, 3, 4})

    def test_a_run_ends_when_its_caller_is_gone_or_it_is_too_old(self):
        self.assertFalse(guard.must_end(caller_gone=False, age=10, limit=20))
        self.assertTrue(guard.must_end(caller_gone=True, age=10, limit=20))
        self.assertTrue(guard.must_end(caller_gone=False, age=20, limit=20))

    def test_a_run_is_asked_once_and_killed_only_after_the_grace_time(self):
        for ending, asked_ago, expected in [
            (False, None, None), (True, None, signal.SIGTERM), (True, 0, None),
            (True, guard.GRACE, None), (True, guard.GRACE + 1, signal.SIGKILL),
        ]:
            self.assertEqual(guard.ending_signal(ending, asked_ago), expected, (ending, asked_ago))

    def test_only_servers_of_a_test_run_are_picked(self):
        own = ["postgres", "-D", "/tmp/pg_virtualenv.aB3xY9/data"]
        found = guard.server_folders({1: own, 2: ["bash"], 3: [], 4: ["postgres", "-D", "/var/lib/x"]})
        self.assertEqual(found, {1: "/tmp/pg_virtualenv.aB3xY9"})


class Install(unittest.TestCase):
    def test_remove_takes_only_the_link_of_this_script(self):
        script = Path(__file__).with_name("install.sh")
        with tempfile.TemporaryDirectory() as home:
            link = Path(home, ".local/bin/pg_virtualenv")
            run = lambda *args: subprocess.run(["sh", script, *args], env={**os.environ, "HOME": home}, check=True)
            run()
            self.assertEqual(link.resolve(), Path(COMMAND).resolve())
            run("remove")
            self.assertFalse(link.is_symlink())
            run("remove")
            link.symlink_to("/bin/true")
            run("remove")
            self.assertTrue(link.is_symlink())


def alive(pid):
    try:
        return Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0] != "Z"
    except OSError:
        return False


def wait_for(ready, seconds=40):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if ready():
            return True
        time.sleep(0.1)
    return False


@unittest.skipUnless(guard.real_program() and sys.platform == "linux", "needs pg_virtualenv")
@unittest.skipIf(os.geteuid() == 0, "as root pg_virtualenv uses the system's own folders")
class RealServer(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.mkdtemp(prefix="pgv-test-")
        self.addCleanup(shutil.rmtree, self.temp, True)

    def start(self, *command, **env):
        self.note = Path(self.temp, "pid")
        script = f'head -1 "$(psql -XAtc "show data_directory" postgres)/postmaster.pid" > {self.note}.new; mv {self.note}.new {self.note}; '
        process = subprocess.Popen([*command, "bash", "-c", script + "sleep 300"], start_new_session=True,
                                   env={**os.environ, "TMPDIR": self.temp, **env},
                                   stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.assertTrue(wait_for(self.note.exists), "the server did not start")
        server = int(self.note.read_text())
        self.addCleanup(lambda: alive(server) and os.kill(server, signal.SIGQUIT))
        return process, server

    def folders(self):
        return list(Path(self.temp).glob("pg_virtualenv.*"))

    def test_without_the_guard_a_killed_run_leaves_its_server(self):
        process, server = self.start(guard.real_program())
        os.killpg(process.pid, signal.SIGKILL)
        process.wait()
        time.sleep(2)
        self.assertTrue(alive(server))

    def test_a_killed_run_leaves_no_server_and_no_folder(self):
        process, server = self.start(COMMAND)
        os.killpg(process.pid, signal.SIGKILL)
        process.wait()
        self.assertTrue(wait_for(lambda: not alive(server) and not self.folders()))

    def test_a_run_past_its_age_limit_ends(self):
        process, server = self.start(COMMAND, PG_VIRTUALENV_MAX_SECONDS="6")
        self.assertNotEqual(process.wait(timeout=40), 0)
        self.assertFalse(alive(server))

    def test_output_and_exit_code_pass_through(self):
        done = subprocess.run([COMMAND, "bash", "-c", "psql -XAtc 'select 6*7' postgres; exit 3"],
                              env={**os.environ, "TMPDIR": self.temp}, stdin=subprocess.DEVNULL,
                              capture_output=True, text=True, timeout=60)
        self.assertIn("42", done.stdout)
        self.assertEqual(done.returncode, 3)
        self.assertEqual(self.folders(), [])


if __name__ == "__main__":
    unittest.main()
