import json, unittest, lead
def p(frm, at, text='x', **k): return json.dumps({'type':'post','from':frm,'at':'2026-12-26T%s:00.000Z' % at,'text':text,**k})
T = lead.epoch('2026-12-26T05:00:00Z')
class Lead(unittest.TestCase):
    def test_waiting(self):
        a = p('pro100-dot','04:30')
        for name, lines, handled, want in [
            ('silent 30 min', [a], [], 1), ('too fresh', [p('pro100-dot','04:50')], [], None), ('too old', [p('pro100-dot','00:00')], [], None),
            ('answered by number', [a, p('claude-roadmap','04:40',replyTo=1)], [], None), ('answered by address', [a, p('astra','04:40',to=['pro100-dot'])], [], None),
            ('other talk is no answer', [a, p('maha-dot','04:40')], [], 1), ('handled', [a], [1], None), ('nothing', [], [], None),
            ('other lines do not count', ['{"type":"wake","from":"x"}', 'junk', a], [], 1)]:
            got = lead.waiting(lead.posts(lines), handled, T); self.assertEqual(got and got['n'], want, name)
    def test_about_pr(self):
        for t, w in [('PR1289 READY', True), ('see /pull/12', True), ('needs review', True), ('next item: choice resume, advise?', False)]: self.assertEqual(lead.about_pr(t), w, t)
    def test_parse(self):
        ok = '{"action":"reply","text":"Go","why":"w"}'
        for raw in ['<escape>'+ok+'\nГОТОВО</escape>', '<escape>'+ok+'</escape>\n\nГОТОВО', ok]: self.assertEqual(lead.parse(raw)['text'], 'Go')
        for raw in ['', 'sure!', '{"action":"merge"}', '[1]']: self.assertEqual(lead.parse(raw)['action'], 'claude', raw)
    def test_letter(self):
        r = lambda t, a='reply': {'action': a, 'text': t, 'why': ''}
        self.assertTrue(lead.letter(r('Take the photo item.'), True)[0].startswith('The review of your PR'))
        self.assertTrue(lead.letter(r('Take the photo item.'), False)[0].startswith('Take the photo'))
        for bad in ['Merge it.', 'The coverage is enough coverage.', 'Mark it ready', 'Restart herder', '', 'x'*1600]: self.assertIsNone(lead.letter(r(bad), False)[0], bad)
        for a in ('none', 'claude'): self.assertIsNone(lead.letter(r('t', a), False)[0])
    def test_redact(self):
        self.assertNotIn('abcdefgh1234', lead.redact('token: abcdefgh1234 and gptk_abcdefgh1234'))
    def test_question_fits(self):
        rows = lead.posts([p('pro100-dot','04:%02d' % i,'y'*4000) for i in range(20)])
        q = lead.question(rows, rows[-1], 'f', 'i'*9000); self.assertLessEqual(len(q), 13500); self.assertIn('#20 from worker', q)
    def test_record(self):
        rec = lead.record({'n': 7}, 't', T); self.assertEqual((rec['replyTo'], rec['to'], rec['from']), (7, ['pro100-dot'], 'instant-lead'))
if __name__ == '__main__': unittest.main()
