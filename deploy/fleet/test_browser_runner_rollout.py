import argparse
import json
import tempfile
from unittest.mock import patch
from pathlib import Path
import unittest

import browser_runner_rollout as runners


class RunnerPlan(unittest.TestCase):
    def test_missing_option_requires_runner_promotion(self):
        switch = ['--chatgpt-runner', '/new', 'old', 'new']
        missing = ['--expect-missing', 'chatgpt-maha']
        for argv, valid in [([], True), (switch + missing, True), (missing, False),
                            (switch + ['--expect-missing', 'unknown'], False),
                            (switch + missing + ['--rollback'], False)]:
            with self.subTest(argv=argv), patch('sys.argv', ['rollout', *argv]):
                parser = argparse.ArgumentParser()
                parser.set_defaults(same_revision_config=False, owner_profiles=None)
                parser.add_argument('--rollback', action='store_true')
                if valid:
                    self.assertEqual(runners.runner_options(parser).expect_missing,
                                     ['chatgpt-maha'] if argv else [])
                else:
                    with patch('sys.stderr'), self.assertRaises(SystemExit) as refused:
                        runners.runner_options(parser)
                    self.assertEqual(refused.exception.code, 2)

    def test_explicit_profiles_win_and_only_unpaired_launches_inherit(self):
        choose = runners.select_profiles
        self.assertEqual(choose(['explicit'], ['live'], False, ['initial']), ['explicit'])
        self.assertEqual(choose(None, ['live'], False, ['initial']), ['live'])
        self.assertEqual(choose(None, [], False, ['initial']), [])
        self.assertEqual(choose(None, None, False, ['initial']), ['initial'])
        self.assertEqual(choose(None, ['live'], True, ['initial']), ['initial'])

    def setUp(self):
        self.docs = {Path('/authority') / name: json.dumps({
            'owner': {'kind': runners.KINDS.get(name, 'chatgpt'), 'instance': name, 'executable': '/old/herder_native_stdio'},
            'generation': 'pinned',
        }).encode() for name in (*runners.NAMES, 'chatgpt-diagnostic')}
        self.new = Path('/new/herder_native_stdio')

    def test_select_exactly_the_named_and_preserve_every_other_field(self):
        plan = runners.plan(self.docs, self.new)
        self.assertEqual(len(plan), len(runners.NAMES))
        for path, data in plan.items():
            self.assertIn(path.name, runners.NAMES)
            original = json.loads(self.docs[path])
            original['owner']['executable'] = str(self.new)
            self.assertEqual(json.loads(data), original)
        self.docs[Path('/authority/duplicate')] = self.docs[Path('/authority/chatgpt-maha')]
        with self.assertRaisesRegex(ValueError, 'duplicate'):
            runners.plan(self.docs, self.new)
        del self.docs[Path('/authority/duplicate')]
        del self.docs[Path('/authority/chatgpt-maha-srv')]
        with self.assertRaisesRegex(ValueError, 'missing'):
            runners.plan(self.docs, self.new)

    def test_the_runners_that_are_not_required_may_be_dropped_from_the_launch(self):
        for alias in sorted(runners.NAMES - runners.REQUIRED):
            del self.docs[Path('/authority') / alias]
        plan = runners.plan(self.docs, self.new)
        self.assertEqual({p.name for p in plan}, runners.REQUIRED)
        expected = {name: (str(self.new), 'new') for name in runners.REQUIRED}
        rows = [(name, 1, str(self.new), 'new') for name in sorted(runners.REQUIRED)]
        self.assertEqual(set(runners.verify(rows, expected)), runners.REQUIRED)
        with self.assertRaisesRegex(ValueError, 'missing'):
            runners.verify(rows[:1], expected)

    def test_wrong_live_hash_missing_or_duplicate_child_fails_acceptance(self):
        expected = {name: (str(self.new), 'correct') for name in runners.NAMES}
        rows = [(name, pid, *value) for pid, (name, value) in enumerate(expected.items(), 1)]
        self.assertEqual(set(runners.verify(rows, expected)), runners.NAMES)
        for bad in (rows[:-1], rows + rows[:1], rows[:-1] + [(*rows[-1][:3], 'old')]):
            with self.assertRaises(ValueError):
                runners.verify(bad, expected)

    def test_only_named_absences_are_allowed_before_switch(self):
        maha, other = 'chatgpt-maha', 'chatgpt-pro100'
        expected = {name: ('/old', 'hash') for name in runners.NAMES}
        rows = [(name, i, *expected[name]) for i, name in enumerate(sorted(expected))]
        for missing, allowed, failure in [
            ({maha}, (), '--expect-missing chatgpt-maha'),
            ({maha}, (maha,), None),
            ({maha, other}, (maha,), '--expect-missing chatgpt-pro100'),
            ({maha, other}, (maha, other), None),
            (set(), ('unknown',), 'unknown'),
            (set(), (maha,), None),
        ]:
            with self.subTest(missing=missing, allowed=allowed):
                live = [row for row in rows if row[0] not in missing]
                if failure:
                    with self.assertRaisesRegex(ValueError, failure):
                        runners.verify(live, expected, allowed)
                else:
                    self.assertEqual(set(runners.verify(live, expected, allowed)), runners.NAMES - missing)
        for bad in [(maha, 99, '/old', 'wrong'), (maha, 99, '/wrong', 'hash'), rows[0]]:
            with self.assertRaisesRegex(ValueError, 'unexpected or duplicate'):
                runners.verify([bad, *rows], expected, (maha,))

    def test_absent_runner_profile_is_staged_and_backed_up_but_required_after_start(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(runners, 'trusted'):
            root = Path(tmp).resolve()
            paths = [root / name for name in sorted(runners.NAMES)]
            for path in paths:
                path.write_bytes(self.docs[Path('/authority') / path.name])
            rows = [(p.name, i, '/old/herder_native_stdio', 'old') for i, p in enumerate(paths)
                    if p.name != 'chatgpt-maha']
            with patch.object(runners, 'children', return_value=rows), patch('sys.stderr') as log:
                selected, expected = runners.stage(paths, self.new, 'old', 'new', root / 'release', 1,
                    lambda p: 'new' if p == self.new else 'old', Path.write_bytes, ('chatgpt-maha',))
            log.write.assert_any_call('chatgpt-maha: expected missing before promotion; required after restart')
            for original, staged in zip(paths, selected, strict=True):
                self.assertEqual(json.loads(staged.read_bytes())['owner']['executable'], str(self.new))
                backup = root / 'runner-backup-release' / f'{original.name}.json'
                self.assertEqual(backup.read_bytes(), self.docs[Path('/authority') / original.name])
                self.assertEqual(original.read_bytes(), backup.read_bytes())
            with self.assertRaisesRegex(ValueError, 'missing ChatGPT children'):
                runners.verify([(name, pid, *expected[name]) for name, pid, *_ in rows], expected)
