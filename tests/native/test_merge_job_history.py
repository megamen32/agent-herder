"""A rollback to a release that knows only the live job store."""
import importlib.util
import json
import pathlib
import tempfile
import unittest

SCRIPT = pathlib.Path(__file__).parents[2] / "deploy/fleet/merge-job-history.py"
spec = importlib.util.spec_from_file_location("merge_job_history", SCRIPT)
script = importlib.util.module_from_spec(spec)
spec.loader.exec_module(script)


def job(ident, state="completed"):
    return {"id": ident, "state": state}


class MergeJobHistory(unittest.TestCase):
    def test_live_record_wins_then_last_line(self):
        merged = script.merge([job("b", "waiting"), job("c")], [job("a"), job("b"), job("a", "failed")])
        self.assertEqual(merged, [job("a", "failed"), job("b", "waiting"), job("c")])

    def test_merge_after_the_old_release_has_worked_for_a_while(self):
        with tempfile.TemporaryDirectory() as root:
            store = pathlib.Path(root, "state.workflow-jobs.json")
            history = pathlib.Path(root, "state.workflow-jobs.history.jsonl")
            history.write_text("".join(json.dumps(job(i)) + "\n" for i in ("old-1", "old-2")) + '{"id":"torn')
            # The old release did not see old-2, ran its key again, and admitted a new job.
            store.write_text(json.dumps({"jobs": [job("live", "waiting"), job("old-2", "running"), job("new")]}))
            script.main(str(store))
            self.assertEqual(
                json.loads(store.read_text())["jobs"],
                [job("old-1"), job("live", "waiting"), job("old-2", "running"), job("new")],
            )
            self.assertFalse(history.exists())
            self.assertTrue(pathlib.Path(root, history.name + ".merged").exists())


if __name__ == "__main__":
    unittest.main()
