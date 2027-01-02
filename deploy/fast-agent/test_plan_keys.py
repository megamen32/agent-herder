import json
import sqlite3
import tempfile
import unittest
from pathlib import Path

import plan_keys


class PlanKeys(unittest.TestCase):
    def test_only_the_plan_of_the_asked_model_gets_a_key(self):
        cases = {
            ("go", "--model", "zai-coding-plan-herder-side/side/glm-x"): ("HERDER_SIDE_API_KEY", "file", "side.key"),
            ("go", "--model", "minimax-coding-plan/Model-1"): ("HERDER_MINIMAX_API_KEY", "database", "minimax-coding-plan"),
            ("go", "--model", "opencodex/side/gpt-x"): None,
            ("go", "--model", "zai-coding-plan-herder-../../glm-x"): None,
            ("go", "--message", "--model"): None,
        }
        for argv, expected in cases.items():
            self.assertEqual(plan_keys.source(list(argv)), expected, argv)

    def test_the_key_is_read_where_opencode_keeps_it(self):
        with tempfile.TemporaryDirectory() as root:
            config, data = Path(root, "config"), Path(root, "data")
            config.mkdir()
            data.mkdir()
            Path(config, "side.key").write_text("file-value\n")
            with sqlite3.connect(Path(data, "opencode.db")) as db:
                db.execute("create table credential(integration_id text, value text, active integer)")
                for value, active in (("old", 0), ("live", 1)):
                    db.execute("insert into credential values(?,?,?)", ("minimax-coding-plan", json.dumps({"key": value}), active))
            db.close()
            self.assertEqual(plan_keys.read(("X", "file", "side.key"), config, data), "file-value")
            self.assertEqual(plan_keys.read(("X", "database", "minimax-coding-plan"), config, data), "live")
            with self.assertRaises(SystemExit):
                plan_keys.read(("X", "database", "another-plan"), config, data)


if __name__ == "__main__":
    unittest.main()
