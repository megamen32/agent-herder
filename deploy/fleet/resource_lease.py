"""Small client for Herder's universal resource lease queue."""
from __future__ import annotations

import json
import hashlib
import fcntl
import os
import subprocess
import threading
import time
import uuid


class ResourceLease:
    def __init__(self, resource: str, bridge: str, *, digest: str, ttl: int = 300):
        self.resource = resource
        self.bridge = bridge
        self.digest = digest
        self.ttl = ttl
        self.session = f"agent-herder-rollout:{uuid.uuid4().hex}"
        self.queue_id = f"rollout-{uuid.uuid4().hex}"
        self._stop = threading.Event()
        self._failure: RuntimeError | None = None

    def _call(self, action: str) -> dict:
        with open(self.bridge, "rb") as binary:
            content = binary.read()
            if hashlib.sha256(content).hexdigest() != self.digest:
                raise RuntimeError("lease_client_digest_mismatch")
        request = {"resource": self.resource, "action": action, "session": self.session,
                   "ttl": self.ttl, "now": int(time.time()), "id": self.queue_id}
        fd = os.memfd_create("herder-lease-client", os.MFD_ALLOW_SEALING)
        try:
            with os.fdopen(os.dup(fd), "wb") as snapshot:
                snapshot.write(content)
            fcntl.fcntl(fd, fcntl.F_ADD_SEALS, fcntl.F_SEAL_WRITE | fcntl.F_SEAL_GROW | fcntl.F_SEAL_SHRINK | fcntl.F_SEAL_SEAL)
            result = subprocess.run([f"/proc/self/fd/{fd}", "--named-lease"], input=json.dumps(request),
                                    text=True, capture_output=True, check=False, pass_fds=(fd,),
                                    timeout=max(1, self.ttl // 2))
        finally:
            os.close(fd)
        if result.returncode or not result.stdout.strip():
            raise RuntimeError("resource_lease_unavailable")
        value = json.loads(result.stdout)
        if value.get("status") != "granted" and action in {"acquire", "renew"}:
            raise RuntimeError("resource_busy")
        return value

    def __enter__(self):
        self.evidence = self._call("acquire")
        self._heartbeat = threading.Thread(target=self._heartbeat_loop, daemon=True)
        self._heartbeat.start()
        return self

    def __exit__(self, exc_type, exc, tb):
        self._stop.set()
        self._heartbeat.join(timeout=2)
        self._call("release")

    def assert_healthy(self) -> None:
        if self._failure is not None:
            raise self._failure

    def _heartbeat_loop(self) -> None:
        interval = max(1, self.ttl // 3)
        while not self._stop.wait(interval):
            try:
                self._call("renew")
            except Exception as error:
                self._failure = RuntimeError(f"resource_lease_renewal_failed: {error}")
                return
