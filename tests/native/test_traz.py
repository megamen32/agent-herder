import json, os, sys, tempfile, threading, unittest
sys.path.insert(0, os.path.join(os.path.dirname(__file__), '../../scripts/traz'))
import ask, evolve, reading, stretch, theory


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
        self.assertEqual([stretch.family(m) for m in ('claude-opus-5-5', 'sonnet', 'gpt-6.3-astra', 'zai/glm-5.4', '', 'unlisted')], ['claude', 'claude', 'gpt', 'glm', 'unknown', 'other'])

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
        kinds = ['none', 'theory', 'general']; row = self.row(); names = [f'try.s1-0.opus.{k}' for k in kinds]
        order = theory.shuffled(names, 's1-0opus')
        verdict = {'judge.s1-0.opus': {'value': {'scores': [2 if n.endswith('theory') else 0 for n in order]}}}
        got = theory.score([row], verdict, ['opus'], kinds)['opus']
        self.assertEqual(got['mean'], {'none': 0, 'theory': 2, 'general': 0}); self.assertEqual(got['pairs']['theory against none'], {'better': 1, 'worse': 0})

    def test_the_catalogue_shows_no_case_ids(self):
        self.assertNotIn('s7-1', theory.shown([{'id': 'e', 'moves': [{'do': 'go', 'cases': ['s7-1']}], 'fails': [{'do': 'no', 'cases': ['s7-1']}]}]))

    def test_table_counts_moves_by_family(self):
        got = theory.table([self.row(), self.row('s2-0', family='glm', way_out=None)], [{'id': 'e', 'moves': [{'do': 'go'}]}],
                           [{'value': {'cases': {'s1-0': {'entry': 'e', 'ended_by': 0}, 's2-0': {'entry': 'e', 'failed': 0}}}}])
        self.assertEqual(got['entries'][0], {'id': 'e', 'cases': 2, 'open': 1, 'families': {'gpt': 1, 'glm': 1}, 'moves': [{'do': 'go', 'ended': 1, 'failed': 1, 'families': {'gpt': 1}}]})

    def test_what_looks_like_a_key_is_masked(self):
        text = stretch.mask('PASSWORD=hunter2hunter curl https://u:topsecret@h.example/ mail a.b@example.com at 10.1.2.3 with Bearer abcdefgh12345')
        for leak in ('hunter2', 'topsecret', 'a.b@', '10.1.2.3', 'abcdefgh12345'): self.assertNotIn(leak, text)

    def test_the_window_holds_the_trouble_and_room_after_it(self):
        calm = [(0, 1, 'ok shell', f'step {n}') for n in range(300)]
        events = calm[:200] + [(0, 6, 'FAILED shell', f'different failure {chr(97 + n)}') for n in range(5)] + calm[:100]
        a, b = stretch.window(events)
        self.assertTrue(a <= 200 and b >= 205 + 15)

    def test_each_harness_gives_the_same_kind_of_steps(self):
        claude = [{'type': 'user', 'message': {'content': 'do it'}}, {'type': 'assistant', 'message': {'content': [{'type': 'tool_use', 'id': '1', 'name': 'Bash', 'input': {'command': 'ls'}}]}},
                  {'type': 'user', 'message': {'content': [{'type': 'tool_result', 'tool_use_id': '1', 'content': 'no such file', 'is_error': True}]}}]
        codex = [{'type': 'response_item', 'payload': {'type': 'message', 'role': 'user', 'content': [{'text': 'do it'}]}},
                 {'type': 'response_item', 'payload': {'type': 'function_call', 'call_id': '1', 'name': 'shell', 'arguments': 'ls'}},
                 {'type': 'response_item', 'payload': {'type': 'function_call_output', 'call_id': '1', 'output': 'Exit code: 1 no such file'}}]
        for reader, rows in ((stretch.claude, claude), (stretch.codex, codex)):
            self.assertEqual([(e[1], e[2].split()[0]) for e in reader(rows)], [(9, 'USER'), (6, 'FAILED')])

    def test_the_text_for_the_agent(self):
        entry = {'name': 'Stale build', 'plain': True, 'signs': ['fix has no effect'], 'must': '', 'but': '', 'moves': [{'do': 'Hash it.'}], 'fails': [{'do': 'Read code.'}]}
        self.assertEqual(theory.render([entry]), '## Stale build\nSigns: fix has no effect\nMoves:\n1. Hash it.\nDoes not work:\n- Read code.\n')

    def test_the_record_breaks_off_inside_the_difficulty(self):
        record = 'head\n' + '\n'.join(f'[{n}] +0min AGENT: step {n}\nmore' for n in range(1, 21))
        cut = theory.broken_off(record, [9, 18])
        self.assertIn('step 12', cut); self.assertNotIn('step 13', cut)
        self.assertIsNone(theory.broken_off(record, [20, 20]))

    def test_a_raw_record_is_asked_with_every_help(self):
        record = 'head\n' + '\n'.join(f'[{n}] AGENT: 100% {n}' for n in range(1, 21))
        jobs = theory.continuations([self.row(steps=[9, 18]), self.row('s1-1', steps=[1])], {'s1': record}, {'short': 'SHORT 5%'}, ['haiku'])
        self.assertEqual([j['id'] for j in jobs], ['try.s1-0.haiku.none', 'try.s1-0.haiku.short'])
        self.assertIn('SHORT 5%', jobs[1]['prompt'])

    def test_the_brief_names_sign_and_move(self):
        self.assertEqual(theory.brief([{'name': 'N', 'signs': ['s', 't'], 'moves': [{'do': 'M.'}]}]), '- N. If: s. Then: M.\n')

    def test_the_watchers_word_reaches_only_its_own_question(self):
        record = 'head\n' + '\n'.join(f'[{n}] AGENT: {n}' for n in range(1, 21)); rows = [self.row(steps=[9, 18])]
        self.assertEqual([j['id'] for j in theory.watching(rows, {'s1': record}, 'T')], ['watch.s1-0.told', 'watch.s1-0.free'])
        jobs = {j['id'].rsplit('.', 1)[1]: j['prompt'] for j in theory.told(rows, {'s1': record}, {'watch.s1-0.told': {'value': {'message': 'LOOK'}}, 'watch.s1-0.free': {'value': {'message': None}}}, ['haiku'])}
        self.assertEqual({k: 'LOOK' in p for k, p in jobs.items()}, {'method': False, 'told': True, 'free': False}); self.assertNotIn('colleague', jobs['free'])

    def test_a_model_goes_on_from_its_own_hand_over_only(self):
        record = 'head\n' + '\n'.join(f'[{n}] AGENT: {n}' for n in range(1, 21)); rows = [self.row(steps=[9, 18])]
        jobs = theory.by_itself(rows, {'s1': record}, {'retell.s1-0.haiku': {'value': {'handover': 'STATE', 'tried': ['x']}}}, ['haiku', 'opus'])
        self.assertEqual([j['id'] for j in jobs], ['try.s1-0.haiku.self']); self.assertIn('STATE', jobs[0]['prompt']); self.assertNotIn('[3] AGENT', jobs[0]['prompt'])

    def test_the_gateway_is_read_from_the_configuration(self):
        config = '{"a": {"options": {"baseURL": "no"}}, "opencodex": {"options": {"baseURL": "https://g/v1", "apiKey": "k1"}}}'
        self.assertEqual(ask.provider(config), ('https://g/v1', 'k1'))

    def test_a_stream_becomes_one_answer(self):
        lines = ['event: x', 'data: {"type": "response.output_text.delta", "delta": "{\\"a\\""}', 'data: {"type": "response.output_text.delta", "delta": ": 1}"}', 'data: {"type": "response.completed", "response": {"model": "gpt-6-luna", "usage": {"n": 1}}}']
        self.assertEqual(ask.gateway_answer(lines), {'is_error': False, 'result': '{"a": 1}', 'modelUsage': {'gpt-6-luna': {'n': 1}}})
        self.assertTrue(ask.gateway_answer(lines[:3])['is_error'])

    def test_no_case_is_used_for_an_edit_and_for_its_check(self):
        got = evolve.batches([self.row(f's{n}-0') for n in range(50)], 3, 5, 10)
        used = [r['case'] for seen, check in got for r in seen + check]
        self.assertEqual((len(got), len(used), len(set(used))), (3, 45, 45))

    def test_a_new_version_must_win_by_more_than_chance(self):
        self.assertEqual(evolve.winner([[0, 1] * 20, [1, 1] * 20]), 1)
        self.assertEqual(evolve.winner([[0], [2]]), 0); self.assertEqual(evolve.winner([[0] * 40, [1] + [0] * 39]), 0)
        self.assertEqual(evolve.winner([[0, 1, 2, 0, 1] * 8, [1, 0, 2, 0, 1] * 8]), 0); self.assertEqual(evolve.winner([[1, 1], [1, 1]]), 0)

    def test_scores_go_back_to_their_version(self):
        order = theory.shuffled(range(3), 's1-0t')
        got = evolve.scored({'judge.s1-0.t': {'value': {'scores': [n * 1 for n in order]}}}, [self.row(), self.row('s2-0')], 't', 3)
        self.assertEqual(got, [{'s1-0': 0}, {'s1-0': 1}, {'s1-0': 2}])

    def test_a_score_outside_the_scale_drops_the_case(self):
        for bad in (3, -1, float('nan'), True, 1.5):
            self.assertEqual(evolve.scored({'judge.s1-0.t': {'value': {'scores': [0, bad]}}}, [self.row()], 't', 2), [{}, {}])

    def test_an_empty_answer_is_no_move(self):
        got = {'a': {'value': {'move': 'look'}}, 'b': {'value': {}}, 'c': {'value': ['x']}, 'd': {'value': {'move': ' '}}}
        self.assertEqual([theory.proposed(got, k) for k in 'abcde'], ['look', None, None, None, None])

    def test_an_editor_without_versions_gives_no_edit(self):
        self.assertEqual(evolve.edits({'value': {'pattern': 'p', 'versions': [' a ', '', 3]}}), ('p', ['a\n\n']))
        self.assertEqual([evolve.edits(a) for a in (None, {'value': {}}, {'value': {'versions': 'text'}}, {'value': {'versions': []}})], [None] * 4)

    def test_an_old_answer_is_not_read_for_a_changed_question(self):
        job = {'id': 'j', 'model': 'gpt-x', 'system': 's', 'prompt': 'new'}; stop = threading.Event(); stop.set()
        with tempfile.TemporaryDirectory() as root:
            os.mkdir(root + '/out')
            with open(root + '/out/j.json', 'w') as f: json.dump({'mark': ask.mark({**job, 'prompt': 'old'}), 'value': {}}, f)
            self.assertEqual(ask.ask(job, root + '/out', stop, root), 'stopped'); self.assertEqual(theory.answers(root, 'out'), {})

    def test_examples_show_only_the_wanted_scores(self):
        text = evolve.examples([self.row(), self.row('s2-0', situation='other')], {'s1-0': 'm1', 's2-0': 'm2'}, {'s1-0': 0, 's2-0': 2}, (0,), 9)
        self.assertIn('m1', text); self.assertNotIn('other', text)

    def test_a_secret_is_hidden_even_when_the_cut_parts_it_from_its_name(self):
        text = 'x' * 500 + ' password=' + 'Canary1Secret7' + ' ' + 'y' * 405
        self.assertNotIn('Secret7', stretch.cut(text, 420, True)); self.assertNotIn('Secret7', stretch.cut('z' * 9000 + text, 420, True))

    def test_opencode_messages_of_both_tables(self):
        old = [{'table': 'message', 'row': {'id': 'm1', 'data': '{"role": "user"}'}}, {'table': 'part', 'row': {'message_id': 'm1', 'time_created': 107, 'data': '{"type": "text", "text": "copy"}'}}]
        new = [{'table': 'session_message', 'row': {'id': 'm1', 'type': 'user', 'seq': 1, 'time_created': 500, 'data': '{"text": "copy"}'}},
               {'table': 'session_message', 'row': {'id': 'm3', 'type': 'assistant', 'seq': 2, 'time_created': 510, 'data': '{"content": [{"type": "text", "text": "closed"}]}'}}]
        self.assertEqual([e for e in stretch.opencode(old)], [(107, 9, 'USER', 'copy')])
        self.assertEqual([e for e in stretch.opencode(old + new)], [(500, 9, 'USER', 'copy'), (510, 4, 'AGENT', 'closed')])

    def test_codex_history_steps(self):
        item = lambda **i: {'table': 'thread_items', 'row': {'created_at_ms': 5, 'item_json': i}}
        got = list(stretch.codex_history([item(type='agentMessage', text='hi'), item(type='commandExecution', command='ls', aggregatedOutput='bad', exitCode=2), {'table': 'other'}]))
        self.assertEqual([(e[1], e[2]) for e in got], [(4, 'AGENT'), (6, 'FAILED shell')])

    def test_another_question_is_another_job(self):
        job = theory.job('a', 'opus', 'S', 'P')
        self.assertEqual(ask.mark(job), ask.mark({**job, 'id': 'b'})); self.assertNotEqual(ask.mark(job), ask.mark({**job, 'prompt': 'Q'}))
        self.assertEqual(ask.record(job, {'result': '{"x": 1}'})['mark'], ask.mark(job))

    def test_the_gateway_gets_system_prompt_and_effort(self):
        body = ask.gateway_body(theory.job('a', 'gpt-6-luna', 'S', 'P', 'low'))
        self.assertEqual((body['instructions'], body['input'][0]['content'][0]['text'], body['reasoning'], body['store']), ('S', 'P', {'effort': 'low'}, False))

    def test_the_judge_does_not_see_which_help_was_given(self):
        kinds = ['none', 'method']; tries = {f'try.s1-0.haiku.{k}': {'value': {'move': f'move {n}'}} for n, k in enumerate(kinds)}
        prompt = theory.judging([self.row()], tries, ['haiku'], kinds)[0]['prompt']
        self.assertTrue('move 0' in prompt and 'move 1' in prompt); self.assertNotIn('method', prompt)
        self.assertEqual(theory.judging([self.row()], {}, ['haiku'], kinds), [])


if __name__ == '__main__': unittest.main()
