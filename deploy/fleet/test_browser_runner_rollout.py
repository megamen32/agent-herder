import json
from pathlib import Path
import unittest

import browser_runner_rollout as runners


class RunnerPlan(unittest.TestCase):
    def test_explicit_profiles_win_and_only_unpaired_launches_inherit(self):
        choose = runners.select_profiles
        self.assertEqual(choose(['explicit'], ['live'], False, ['initial']), ['explicit'])
        self.assertEqual(choose(None, ['live'], False, ['initial']), ['live'])
        self.assertEqual(choose(None, [], False, ['initial']), [])
        self.assertEqual(choose(None, None, False, ['initial']), ['initial'])
        self.assertEqual(choose(None, ['live'], True, ['initial']), ['initial'])

    def setUp(self):
        self.docs = {Path('/authority') / name: json.dumps({
            'owner': {'kind': 'chatgpt', 'instance': name, 'executable': '/old/herder_native_stdio'},
            'generation': 'pinned',
        }).encode() for name in (*runners.NAMES, 'chatgpt-diagnostic')}
        self.new = Path('/new/herder_native_stdio')

    def test_select_exactly_four_and_preserve_every_other_field(self):
        plan = runners.plan(self.docs, self.new)
        self.assertEqual(len(plan), 4)
        for path, data in plan.items():
            self.assertIn(path.name, runners.NAMES)
            original = json.loads(self.docs[path])
            original['owner']['executable'] = str(self.new)
            self.assertEqual(json.loads(data), original)
        self.docs[Path('/authority/duplicate')] = self.docs[Path('/authority/chatgpt-maha')]
        with self.assertRaisesRegex(ValueError, 'duplicate'):
            runners.plan(self.docs, self.new)
        del self.docs[Path('/authority/duplicate')]
        del self.docs[Path('/authority/chatgpt-maha')]
        with self.assertRaisesRegex(ValueError, 'missing'):
            runners.plan(self.docs, self.new)

    def test_wrong_live_hash_missing_or_duplicate_child_fails_acceptance(self):
        expected = {name: (str(self.new), 'correct') for name in runners.NAMES}
        rows = [(name, pid, *value) for pid, (name, value) in enumerate(expected.items(), 1)]
        self.assertEqual(set(runners.verify(rows, expected)), runners.NAMES)
        for bad in (rows[:-1], rows + rows[:1], rows[:-1] + [(*rows[-1][:3], 'old')]):
            with self.assertRaises(ValueError):
                runners.verify(bad, expected)
