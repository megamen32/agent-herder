import io
import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parents[2] / "deploy/limit-readings"))
from requests import new_rows, row, weeks  # noqa: E402

NAMES = {"main": "maha"}


def entry(**more):
    base = {"timestamp": 1798515306077, "accountLogLabel": "main", "status": 200, "model": "m", "clientName": "opencode",
            "conversationId": "c", "usage": {"inputTokens": 100, "cachedInputTokens": 60, "cacheCreationInputTokens": 10, "outputTokens": 7}}
    return {**base, **more}


class Requests(unittest.TestCase):
    def test_a_request_becomes_a_row(self):
        self.assertEqual(row(entry(), NAMES), {"account": "maha", "client": "opencode", "conversation": "c", "model": "m",
                                               "at_ms": 1798515306077, "tokens": [30, 7, 60, 10], "refused": ""})

    def test_refusals_carry_their_code(self):
        for more, expected in [({"status": 400, "attempts": [{}, {"errorCode": "cyber_policy"}]}, "cyber_policy"), ({"status": 503, "usage": None}, "http_503")]:
            self.assertEqual(row(entry(**more), NAMES)["refused"], expected)

    def test_other_accounts_and_hang_ups_are_left_out(self):
        for more in [{"accountLogLabel": None}, {"accountLogLabel": "x"}, {"status": 499}]:
            self.assertIsNone(row(entry(**more), NAMES))

    def test_only_whole_new_lines_are_read(self):
        old, new = (json.dumps(entry(timestamp=t), separators=(",", ":")).encode() + b"\n" for t in (1700000000000, 1798515306077))
        text = old + new + new[:20]
        for offset, count in [(0, 1), (len(old), 1), (len(old + new), 0), (len(text) + 5, 1)]:
            end, rows = new_rows(io.BytesIO(text), offset, 1798000000000, NAMES)
            self.assertEqual((end, len(rows)), (len(old + new), count), offset)

    def test_weeks_name_the_accounts(self):
        accounts = [{"name": "maha", "label": "main", "quota": "a"}, {"name": "gone", "label": "x", "quota": "b"}]
        self.assertEqual(weeks({"quotas": {"a": {"weeklyResetAt": 5}}}, accounts), [{"account": "maha", "label": "main", "reset_at": 5}])


if __name__ == "__main__":
    unittest.main()
