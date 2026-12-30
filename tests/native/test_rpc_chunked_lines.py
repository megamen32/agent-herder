#!/usr/bin/env python3
"""An answer split by a pipe chunk boundary is not decoded half-way.

The deepseek fixture died on `'utf-8' codec can't decode byte 0xd1 in position
8191` when an os.read ended in the middle of a Cyrillic letter: the helper
decoded every raw chunk instead of whole lines.
"""
import os
import stat
import tempfile
import unittest
from pathlib import Path

from ahap_opencode_stand import RpcProcess

CHILD = """#!/usr/bin/env python3
import sys, time
sys.stdin.readline()  # the request goes first; the answer is split around it
filler = "а" * 8000
whole = '{"id":1,"result":{"text":"' + filler + '"}}'
raw = whole.encode()
cut = next(i for i in range(8100, 9000) if raw[i] & 0xC0 == 0x80)  # inside a letter
out = sys.stdout.buffer
out.write(raw[:cut]); out.flush(); time.sleep(0.3)
out.write(raw[cut:] + b"\\n"); out.flush(); time.sleep(0.2)
"""


class ChunkedLines(unittest.TestCase):
    def test_line_split_by_a_chunk_still_parses(self):
        with tempfile.TemporaryDirectory(prefix="herder-rpc-chunk-") as root:
            child = Path(root) / "child"
            child.write_text(CHILD)
            child.chmod(0o755)
            rpc = RpcProcess(child, "ignored", dict(os.environ))
            try:
                self.assertEqual(rpc.request("m", {})["text"].endswith("а" * 10), True)
            finally:
                rpc.close()


if __name__ == "__main__":
    unittest.main()
