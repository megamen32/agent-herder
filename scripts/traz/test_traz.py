import os, sys, unittest
sys.path.insert(0, os.path.dirname(__file__))
import ask, reading, stretch


class Traz(unittest.TestCase):
    def test_answer_is_found_in_a_fence(self):
        self.assertEqual(ask.parsed('Here:\n```json\n{"a": {"b": 1}}\n```'), {'a': {'b': 1}})
        self.assertIsNone(ask.parsed('no object')); self.assertIsNone(ask.parsed('{broken'))

    def test_only_a_used_up_limit_stops_the_run(self):
        self.assertTrue(ask.limited({'is_error': True, 'result': 'You have hit your weekly limit'}))
        self.assertFalse(ask.limited({'is_error': False, 'result': 'the usage limit in the text'}))
        self.assertFalse(ask.limited({'is_error': True, 'result': 'no answer'}))

    def test_parts_do_not_overlap_and_lose_nothing(self):
        keys = [f's{n}' for n in range(103)]
        parts = reading.split(keys)
        self.assertEqual(sorted(sum(parts.values(), [])), sorted(keys))
        self.assertEqual(len(parts['held']), 21); self.assertLessEqual(abs(len(parts['opus']) - len(parts['sonnet'])), 1)

    def test_record_text_is_put_in_literally(self):
        job = reading.jobs({'held': ['k'], 'both': [], 'opus': [], 'sonnet': []}, {'k': '100%s \\1'})[0]
        self.assertIn('100%s \\1', job['prompt']); self.assertEqual(job['id'], 'k.opus')

    def test_model_families(self):
        self.assertEqual([stretch.family(m) for m in ('claude-opus-5-5', 'sonnet', 'gpt-6.3-astra', 'zai/glm-5.4', '')], ['claude', 'claude', 'gpt', 'glm', 'other'])

    def test_model_is_taken_from_where_each_harness_writes_it(self):
        self.assertEqual(stretch.facts([{'message': {'model': 'claude-opus-5'}, 'cwd': '/a'}]), {'model': 'claude-opus-5', 'cwd': '/a'})
        self.assertEqual(stretch.facts([{'payload': {'model': 'gpt-6', 'effort': 'low', 'cwd': '/b'}}]), {'model': 'gpt-6', 'effort': 'low', 'cwd': '/b'})
        self.assertEqual(stretch.facts([{'row': {'data': '{"model": {"modelID": "glm-5", "variant": "high"}}'}}]), {'model': 'glm-5', 'effort': 'high'})


if __name__ == '__main__': unittest.main()
