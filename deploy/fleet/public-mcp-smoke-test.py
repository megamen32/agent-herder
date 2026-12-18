#!/usr/bin/env python3
"""Exercise the post-rollout probe and its blocked grant status without live access."""

import json
from pathlib import Path
import runpy
import unittest
from unittest.mock import Mock, patch

SOURCE = Path(__file__).with_name("public-mcp-smoke.py")


class PublicSmokeTest(unittest.TestCase):
    def setUp(self):
        self.module = runpy.run_path(str(SOURCE))
        self.origin = self.module["ORIGIN"]
        self.metadata = self.module["RESOURCE_PATH"]
        self.exchanges = []

    def probe(self, *, generation=(123, "invocation"), changed=False, challenge=None):
        results = [
            (401, challenge or f'Bearer resource_metadata="{self.origin}{self.metadata}"',
             {"code": "unauthorized", "effect": "none"}),
            (200, "", {"resource": self.origin + "/mcp", "authorization_servers": [self.origin],
                       "bearer_methods_supported": ["header"], "scopes_supported": ["agent-herder:owner"]}),
            (200, "", {"issuer": self.origin, "authorization_endpoint": self.origin + "/oauth/authorize",
                       "token_endpoint": self.origin + "/oauth/token", "response_types_supported": ["code"],
                       "code_challenge_methods_supported": ["S256"], "grant_types_supported": ["authorization_code"]}),
            (401, "", {"code": "unauthorized", "effect": "none"}),
            (401, "", {"error": "invalid_client", "untrusted_value": "not-for-the-receipt"}),
        ]

        def exchange(*args, **kwargs):
            self.exchanges.append((args, kwargs))
            return results[len(self.exchanges) - 1]

        run = self.module["run"]
        read_identity = Mock(side_effect=[generation, None if changed else generation])
        with patch.dict(run.__globals__, exchange=exchange):
            return run("unit-smoke-01", "a" * 40, "b" * 64, "93.184.215.14", read_identity)

    def test_public_checks_pass_but_missing_approval_blocks_success(self):
        report = self.probe()
        self.assertEqual(report["status"], "BLOCKED")
        self.assertEqual(report["grant"]["reason"], "approved_external_qa_client_and_matching_sso_principal_missing")
        self.assertEqual(report["installed"]["source_sha"], "a" * 40)
        self.assertEqual([x["http_status"] for x in report["checks"]], [401, 200, 200, 401, 401])
        self.assertTrue(all(x["pass"] for x in report["checks"]))
        self.assertEqual([a[0][1] for a in self.exchanges], [x["request_id"] for x in report["checks"]])
        self.assertFalse(any("cookie" in str(x).lower() for x in self.exchanges))
        self.assertNotIn("not-for-the-receipt", json.dumps(report))

    def test_bad_challenge_is_not_followed_or_accepted(self):
        report = self.probe(challenge='Bearer resource_metadata="https://other.invalid/private"')
        self.assertEqual(report["status"], "FAIL")
        self.assertFalse(report["checks"][0]["pass"])
        self.assertEqual(self.exchanges[1][0][2], self.metadata)
        self.assertNotIn("other.invalid", json.dumps(report))

    def test_no_requests_when_installed_identity_is_missing(self):
        report = self.probe(generation=None)
        self.assertEqual(report["status"], "FAIL")
        self.assertFalse(self.exchanges)

    def test_generation_change_invalidates_evidence(self):
        report = self.probe(changed=True)
        self.assertEqual(report["status"], "FAIL")
        self.assertFalse(report["installed"]["stable"])

    def test_public_dns_ip_rejects_private_or_non_unicast_hosts(self):
        for value in ("127.0.0.1", "192.168.2.100", "https://agent.bezrabotnyi.com", "224.0.0.1"):
            with self.assertRaises(ValueError):
                self.module["public_ip"](value)
        self.assertEqual(self.module["public_ip"]("93.184.215.14"), "93.184.215.14")


if __name__ == "__main__":
    unittest.main()
