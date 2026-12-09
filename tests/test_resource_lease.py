import json
import time
import unittest
from unittest.mock import patch

from deploy.fleet.resource_lease import ResourceLease


class ResourceLeaseTests(unittest.TestCase):
    def test_lease_uses_unique_identity_and_heartbeats(self):
        calls = []

        def bridge(command, **kwargs):
            request = json.loads(kwargs["input"])
            calls.append(request)
            if request["action"] not in {"acquire", "renew", "release"}:
                return type("Result", (), {"returncode": 1, "stdout": ""})()
            return type("Result", (), {"returncode": 0, "stdout": '{"status":"granted"}'})()

        with patch("deploy.fleet.resource_lease.subprocess.run", side_effect=bridge):
            with ResourceLease("agent-herder.service", "/bridge", ttl=3):
                time.sleep(1.1)

        actions = [call["action"] for call in calls]
        self.assertEqual(actions[0], "acquire")
        self.assertIn("renew", actions)
        self.assertEqual(actions[-1], "release")
        self.assertNotEqual(calls[0]["session"], f"agent-herder-rollout:{__import__('os').getpid()}")
        self.assertEqual(calls[0]["session"], calls[-1]["session"])
        self.assertEqual(calls[0]["id"], calls[-1]["id"])


if __name__ == "__main__":
    unittest.main()
