"""The release receipt script must never hold the unit start hostage.

Observed 2026-12-23 13:10: ExecStartPost herder-receipt-update.py stayed alive while journald took
no records for three minutes (its stdout is the journal), the start job hit TimeoutStartSec=90 s and
systemd stopped a healthy service. The script also asked for the launch policy without the Host header
the server requires (403 x 20, ~20 s wasted at every start)."""
import fcntl
import http.server
import importlib.util
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import threading
import time
import unittest

HERE = Path(__file__).resolve().parent
SCRIPT = HERE / "herder-receipt-update.py"
PUBLIC_HOST = "agent.bezrabotnyi.com"


def load():
    spec = importlib.util.spec_from_file_location("receipt_update", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class Stub(http.server.BaseHTTPRequestHandler):
    """The real server: 403 without the public Host, 200 with an ETag when the Host is right."""
    mode = "policy"

    def do_GET(self):
        if type(self).mode == "silent":
            time.sleep(30)
            return
        if self.headers.get("Host") != PUBLIC_HOST:
            self.send_response(403)
            self.send_header("content-length", "0")
            self.end_headers()
            return
        if self.path.startswith("/api/sessions"):
            self.send_response(401)  # the catalog needs a login: the server is up, that is all the probe asks
            self.send_header("content-length", "0")
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("ETag", '"policy-etag"')
        self.send_header("content-length", "0")
        self.end_headers()

    def log_message(self, *args):
        pass


class WithStub(unittest.TestCase):
    def setUp(self):
        Stub.mode = "policy"
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub)
        self.server.daemon_threads = True
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.shutdown)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}/api/automation/launch-policy"
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)


class PolicyRequest(WithStub):
    def test_the_stub_rejects_a_request_without_the_public_host(self):
        import urllib.error
        import urllib.request
        with self.assertRaises(urllib.error.HTTPError) as caught:
            urllib.request.urlopen(self.url, timeout=3)
        self.assertEqual(caught.exception.code, 403)

    def test_etag_is_read_with_the_public_host_header(self):
        module = load()
        module.POLICY_URL = self.url
        started = time.monotonic()
        etag = module.live_policy_etag(time.monotonic() + 10)
        self.assertEqual(etag, '"policy-etag"')
        self.assertLess(time.monotonic() - started, 3, "a healthy answer must not wait")

    def test_a_server_that_never_answers_is_bounded_by_the_one_deadline(self):
        Stub.mode = "silent"
        module = load()
        module.POLICY_URL = self.url
        started = time.monotonic()
        self.assertIsNone(module.live_policy_etag(time.monotonic() + 1.5))
        self.assertLess(time.monotonic() - started, 4)


class WarmupProbe(WithStub):
    def test_a_server_that_answers_401_to_the_catalog_is_ready(self):
        module = load()
        module.SESSIONS_URL = self.url.replace("/api/automation/launch-policy", "/api/sessions")
        started = time.monotonic()
        self.assertTrue(module.sessions_ready(timeout=5.0))
        self.assertLess(time.monotonic() - started, 3)

    def test_a_server_that_never_answers_is_not_ready(self):
        Stub.mode = "silent"
        module = load()
        module.SESSIONS_URL = self.url.replace("/api/automation/launch-policy", "/api/sessions")
        self.assertFalse(module.sessions_ready(timeout=1.5))


class Output(WithStub):
    def test_log_goes_to_the_file_and_never_to_stdout(self):
        module = load()
        module.LOG_PATH = str(self.root / "receipt.log")
        before = os.dup(1)
        read_end, write_end = os.pipe()
        os.dup2(write_end, 1)
        try:
            module.log("hello")
        finally:
            os.dup2(before, 1)
            os.close(before)
            os.close(write_end)
        self.assertEqual(os.read(read_end, 100), b"", "stdout is the journal: nothing may go there")
        os.close(read_end)
        self.assertIn("receipt: hello", Path(module.LOG_PATH).read_text())

    def run_script(self, *, stdout, extra_env=None, bin_dir=None):
        env = dict(os.environ, HERDER_RECEIPT_PATH=str(self.root / "release-receipt.json"),
                   HERDER_RECEIPT_LOG=str(self.root / "receipt.log"),
                   HERDER_RECEIPT_UNIT="no-such-unit-for-test.service",
                   HERDER_RECEIPT_POLICY_URL=self.url)
        if bin_dir:
            env["PATH"] = f"{bin_dir}:{env['PATH']}"
        env.update(extra_env or {})
        return subprocess.Popen([sys.executable, str(SCRIPT)], stdout=stdout, stderr=subprocess.STDOUT,
                                stdin=subprocess.DEVNULL, env=env)

    def test_a_full_unread_stdout_does_not_hold_the_script(self):
        read_end, write_end = os.pipe()
        flags = fcntl.fcntl(write_end, fcntl.F_GETFL)
        fcntl.fcntl(write_end, fcntl.F_SETFL, flags | os.O_NONBLOCK)
        try:
            while True:
                os.write(write_end, b"x" * 4096)
        except BlockingIOError:
            pass
        fcntl.fcntl(write_end, fcntl.F_SETFL, flags)  # the child sees a blocking, full pipe
        child = self.run_script(stdout=write_end)
        try:
            self.assertEqual(child.wait(timeout=10), 0)
        finally:
            if child.poll() is None:
                child.kill()
            os.close(read_end)
            os.close(write_end)
        self.assertIn("receipt:", (self.root / "receipt.log").read_text())

    def test_the_whole_script_ends_at_one_deadline(self):
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        slow = bin_dir / "systemctl"
        slow.write_text("#!/bin/sh\nsleep 30\n")
        slow.chmod(slow.stat().st_mode | stat.S_IXUSR)
        started = time.monotonic()
        child = self.run_script(stdout=subprocess.DEVNULL, bin_dir=bin_dir,
                                extra_env={"HERDER_RECEIPT_DEADLINE_S": "1.5"})
        self.assertEqual(child.wait(timeout=15), 0)
        self.assertLess(time.monotonic() - started, 6)
        self.assertIn("deadline", (self.root / "receipt.log").read_text())


class DropIn(unittest.TestCase):
    def test_start_post_output_never_reaches_the_journal(self):
        text = (HERE / "96-release-receipt.conf").read_text()
        lines = [line for line in text.splitlines() if line.startswith("ExecStartPost=")]
        self.assertEqual(len(lines), 1)
        line = lines[0]
        self.assertTrue(line.startswith("ExecStartPost=-"), "a receipt problem must not fail the start")
        self.assertIn("herder-receipt-update.py", line)
        self.assertIn(">>", line, "stdout must go to a file")
        self.assertIn("2>&1", line, "stderr (tracebacks) must go to the same file")
        self.assertIn("</dev/null", line)


if __name__ == "__main__":
    unittest.main()
