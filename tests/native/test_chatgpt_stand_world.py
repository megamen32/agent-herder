#!/usr/bin/env python3
"""A dead stand world is named with its exit and stderr, not reported as an empty JSON answer.

Run 52434229236 (29.12, pages_late): the world process died mid-run and the next
world.ask read its closed stdout, so the smoke failed with `Expecting value: line 1
column 1 (char 0)` instead of naming the death.
"""
import json
from pathlib import Path
import socket
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "chatgpt_stand"))
from stand import World  # noqa: E402


class WorldDeath(unittest.TestCase):
    def test_ask_names_a_dead_world(self):
        with tempfile.TemporaryDirectory(prefix="herder-world-death-") as root:
            world = World(Path(root), "deepseek")
            self.assertIn("sock", world.ready, "the world booted")
            world.process.kill()
            world.process.wait(15)
            with self.assertRaisesRegex(RuntimeError, "the world process is gone"):
                world.ask({"only": [0]})
            world.close()

    def test_a_command_naming_a_gone_tab_does_not_kill_the_world(self):
        # world.mjs once died on `tabs.get(999).page` (run 52434229236) and the next
        # ask failed as `Expecting value: line 1 column 1 (char 0)`.
        with tempfile.TemporaryDirectory(prefix="herder-world-gone-tab-") as root:
            world = World(Path(root), "deepseek")
            self.assertIn("sock", world.ready, "the world booted")
            answer = world.ask({"close": 999})
            self.assertIn("error", answer, f"the world names the bad command: {answer}")
            self.assertEqual(world.ask({"only": [0]}), True, "the world keeps answering")
            world.close()

    def test_a_client_that_dies_with_an_unread_answer_does_not_kill_the_world(self):
        # Run 52548237352: herder went away with an answer still unread, the socket was reset,
        # and the line reader of the bridge threw that error at the whole process.
        with tempfile.TemporaryDirectory(prefix="herder-world-reset-") as root:
            world = World(Path(root), "deepseek")
            for _ in range(5):
                client = socket.socket(socket.AF_UNIX)
                client.connect(world.ready["sock"])
                client.sendall(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize"}).encode() + b"\n")
                client.recv(1)  # the rest of the answer stays unread: closing now resets the socket
                client.close()
            self.assertEqual(world.ask({"only": [0]}), True, "the world keeps answering")
            world.close()


if __name__ == "__main__":
    unittest.main()
