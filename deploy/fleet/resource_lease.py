"""Small client for Herder's universal resource lease queue."""
from __future__ import annotations

import json
import os
import subprocess
import time


class ResourceLease:
    def __init__(self, resource: str, bridge: str, *, ttl: int = 300):
        self.resource = resource
        self.bridge = bridge
        self.ttl = ttl
        self.session = f"agent-herder-rollout:{os.getpid()}"
        self.queue_id = f"rollout-{os.getpid()}-{time.time_ns()}"

    def _call(self, action: str) -> dict:
        request = {"resource": self.resource, "action": action, "session": self.session,
                   "ttl": self.ttl, "now": int(time.time()), "id": self.queue_id}
        result = subprocess.run([self.bridge, "--advisory-queue"], input=json.dumps(request),
                                text=True, capture_output=True, check=False)
        if result.returncode or not result.stdout.strip():
            raise RuntimeError("resource_lease_unavailable")
        value = json.loads(result.stdout)
        if value.get("status") != "granted" and action == "acquire":
            raise RuntimeError("resource_busy")
        return value

    def __enter__(self):
        self.evidence = self._call("acquire")
        return self

    def __exit__(self, exc_type, exc, tb):
        if exc_type is None:
            self._call("release")
