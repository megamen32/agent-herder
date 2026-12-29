import os, sys, unittest
sys.path.insert(0, os.path.dirname(__file__))
import ask, reading, stretch, theory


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

    def row(self, case='s1-0', **more):
        return {'case': case, 'family': 'gpt', 'situation': 'stuck', 'way_out': 'looked', 'found_by': 'agent', 'confidence': 0.9, **more}

    def test_a_stretch_read_twice_counts_once(self):
        value = {'value': {'difficulties': [{'situation': 'x'}]}}
        rows = theory.cases({'both': ['a'], 'sonnet': ['b']}, {'a.opus': value, 'a.sonnet': value, 'b.sonnet': value}, {'a': {}, 'b': {'family': 'glm'}}, ('both', 'sonnet'))
        self.assertEqual([(r['case'], r['family']) for r in rows], [('a-0', None), ('b-0', 'glm')])

    def test_only_cases_with_a_known_way_out_are_tested(self):
        rows = [self.row(), self.row(way_out=None), self.row(found_by='nobody'), self.row(confidence=0.3)]
        self.assertEqual(len(theory.testable(rows)), 1)

    def test_scores_go_back_to_the_help_they_belong_to(self):
        row = self.row(); names = [f'try.s1-0.opus.{k}' for k in theory.HELP]
        order = theory.shuffled(names, 's1-0opus')
        verdict = {'judge.s1-0.opus': {'value': {'scores': [2 if n.endswith('theory') else 0 for n in order]}}}
        got = theory.score([row], verdict, ['opus'])['opus']
        self.assertEqual(got['mean'], {'none': 0, 'theory': 2, 'general': 0} | {}); self.assertEqual(got['theory_against']['none'], {'better': 1, 'worse': 0})

    def test_the_catalogue_shows_no_case_ids(self):
        self.assertNotIn('s7-1', theory.shown([{'id': 'e', 'moves': [{'do': 'go', 'cases': ['s7-1']}], 'fails': [{'do': 'no', 'cases': ['s7-1']}]}]))

    def test_table_counts_moves_by_family(self):
        got = theory.table([self.row(), self.row('s2-0', family='glm', way_out=None)], [{'id': 'e', 'moves': [{'do': 'go'}]}],
                           [{'value': {'cases': {'s1-0': {'entry': 'e', 'ended_by': 0}, 's2-0': {'entry': 'e', 'failed': 0}}}}])
        self.assertEqual(got['entries'][0], {'id': 'e', 'cases': 2, 'open': 1, 'families': {'gpt': 1, 'glm': 1}, 'moves': [{'do': 'go', 'ended': 1, 'failed': 1, 'families': {'gpt': 1}}]})


if __name__ == '__main__': unittest.main()
