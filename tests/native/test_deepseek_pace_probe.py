"""Synthetic MCP boundary: no real browser, account, or messages."""
import unittest

from deepseek_pace_probe import over_pace_result


def refusal(reason, effect="none", error=True, code="delivery_refused"):
    return {"isError": error, "structuredContent": {"code": code, "reason": reason, "effect": effect}}


REQUEST = {"session_ref": "fixture", "mode": "current", "message": "fixture",
           "request_key": "over-pace"}
UNCLAIMED = refusal("not_claimed")
PACED = refusal("deepseek_pace retry after 1s")


class ProbeTests(unittest.TestCase):
    def fixture(self, responses):
        calls, reads = [], []

        def send(request):
            calls.append(dict(request))
            return responses[len(calls) - 1][0]

        def read(task_id):
            reads.append(task_id)
            return responses[len(calls) - 1][1]

        return send, read, calls, reads

    def task(self, ident, result, status="completed"):
        return {"taskId": ident}, {"taskId": ident, "status": status, "result": result}

    def test_retry_only_the_explicit_unclaimed_none_effect_receipt(self):
        for first in (self.task("one", UNCLAIMED), (UNCLAIMED, None)):
            with self.subTest(first=first):
                send, read, calls, reads = self.fixture([first, self.task("two", PACED)])
                self.assertEqual(over_pace_result(send, read, REQUEST), PACED)
                self.assertEqual(calls, [REQUEST, REQUEST])
                self.assertEqual(reads, (["one"] if first[1] else []) + ["two"])

    def test_never_retry_other_or_uncertain_receipts(self):
        for result in (PACED, refusal("outcome_unknown", "unknown"),
                       refusal("not_claimed", "unknown"), refusal("not_claimed", "sent"),
                       refusal("not_claimed", error=False), refusal("not_claimed", code="other"),
                       {"isError": True, "structuredContent": None}, refusal("denied")):
            with self.subTest(result=result):
                send, read, calls, reads = self.fixture([self.task("one", result)])
                self.assertEqual(over_pace_result(send, read, REQUEST), result)
                self.assertEqual(calls, [REQUEST])
                self.assertEqual(reads, ["one"])

    def test_retry_is_bounded_to_one_and_requires_valid_correlation(self):
        send, read, calls, reads = self.fixture([self.task("one", UNCLAIMED), self.task("two", UNCLAIMED)])
        self.assertEqual(over_pace_result(send, read, REQUEST), UNCLAIMED)
        self.assertEqual(calls, [REQUEST, REQUEST])
        self.assertEqual(reads, ["one", "two"])
        for terminal in ({"taskId": "foreign", "status": "completed", "result": UNCLAIMED},
                         {"taskId": "one", "status": "failed", "result": UNCLAIMED}):
            send, read, calls, _ = self.fixture([({"taskId": "one"}, terminal)])
            with self.assertRaises(AssertionError):
                over_pace_result(send, read, REQUEST)
            self.assertEqual(calls, [REQUEST])

    def test_never_replay_without_an_explicit_request_key(self):
        send, read, calls, reads = self.fixture([self.task("one", UNCLAIMED)])
        request = {k: v for k, v in REQUEST.items() if k != "request_key"}
        self.assertEqual(over_pace_result(send, read, request), UNCLAIMED)
        self.assertEqual(calls, [request])
        self.assertEqual(reads, ["one"])

    def test_direct_unknown_without_task_is_not_retried(self):
        send, read, calls, reads = self.fixture([(refusal("outcome_unknown", "unknown"), None)])
        with self.assertRaises(AssertionError):
            over_pace_result(send, read, REQUEST)
        self.assertEqual(calls, [REQUEST])
        self.assertEqual(reads, [])


if __name__ == "__main__":
    unittest.main()
