import json
import time
import unittest
from unittest.mock import patch

from deploy.fleet.resource_lease import ResourceLease


class ResourceLeaseTests(unittest.TestCase):
    def test_execution_uses_verified_bytes_after_path_replacement(self):
        import hashlib
        import os
        import tempfile
        from pathlib import Path
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / "herder-http"
            binary.write_bytes(b"approved")
            def execute(command, **kwargs):
                binary.write_bytes(b"replacement")
                fd = kwargs["pass_fds"][0]
                self.assertEqual(os.pread(fd, 100, 0), b"approved")
                self.assertEqual(command[0], f"/proc/self/fd/{fd}")
                return type("Result", (), {"returncode": 0, "stdout": '{"status":"granted"}'})()
            with patch("deploy.fleet.resource_lease.subprocess.run", side_effect=execute):
                ResourceLease("service", str(binary), digest=hashlib.sha256(b"approved").hexdigest())._call("acquire")
    def test_digest_change_refuses_subprocess(self):
        import tempfile
        from pathlib import Path
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / "herder-http"
            binary.write_bytes(b"not-the-approved-binary")
            with patch("deploy.fleet.resource_lease.subprocess.run") as call:
                with self.assertRaisesRegex(RuntimeError, "lease_client_digest_mismatch"):
                    with ResourceLease("agent-herder.service", str(binary), digest="0" * 64):
                        pass
                call.assert_not_called()

    def test_lease_uses_unique_identity_and_heartbeats(self):
        import hashlib
        import tempfile
        from pathlib import Path
        calls = []

        def bridge(command, **kwargs):
            request = json.loads(kwargs["input"])
            calls.append(request)
            if request["action"] not in {"acquire", "renew", "release"}:
                return type("Result", (), {"returncode": 1, "stdout": ""})()
            return type("Result", (), {"returncode": 0, "stdout": '{"status":"granted"}'})()

        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / "herder-http"
            binary.write_bytes(b"fixture")
            with patch("deploy.fleet.resource_lease.subprocess.run", side_effect=bridge):
                with ResourceLease("agent-herder.service", str(binary), digest=hashlib.sha256(b"fixture").hexdigest(), ttl=3):
                    time.sleep(1.1)

        actions = [call["action"] for call in calls]
        self.assertEqual(actions[0], "acquire")
        self.assertIn("renew", actions)
        self.assertEqual(actions[-1], "release")
        self.assertNotEqual(calls[0]["session"], f"agent-herder-rollout:{__import__('os').getpid()}")
        self.assertEqual(calls[0]["session"], calls[-1]["session"])
        self.assertEqual(calls[0]["id"], calls[-1]["id"])

    def test_competing_lease_is_rejected(self):
        import hashlib
        import tempfile
        from pathlib import Path
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / "herder-http"
            binary.write_bytes(b"fixture")
            result = type("Result", (), {"returncode": 0, "stdout": '{"status":"queued"}'})()
            with patch("deploy.fleet.resource_lease.subprocess.run", return_value=result):
                with self.assertRaisesRegex(RuntimeError, "resource_busy"):
                    with ResourceLease("agent-herder.service", str(binary), digest=hashlib.sha256(b"fixture").hexdigest()):
                        pass


if __name__ == "__main__":
    unittest.main()
