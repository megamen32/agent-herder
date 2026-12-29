#!/usr/bin/env python3
"""Improve the words of the method: a model edits, only what scores better on cases it did not see stays.

usage: evolve.py DIR ROUNDS AGENT JUDGE EDITOR   (writes DIR/evolve/)
Like a genetic algorithm (GEPA, TextGrad), but the changes are proposed by a reader of the failures.
"""
import json, os, random, sys
import ask, theory

EDIT = '''An AI agent reads the instruction below before it decides its next move in the middle of a piece of work. It is meant to help it to notice in time that it is in trouble and to find the move that gets the work going again.

INSTRUCTION
%(method)s
END OF INSTRUCTION

Cases where the agent with this instruction proposed something else than what in fact helped:
%(misses)s

Cases where it found it:
%(hits)s

Look for what the misses have in common: what did the agent not ask itself? Write three different better versions of the instruction. Each must work for any task, name nothing from the cases, be at most %(limit)d characters long, and keep what seems to have worked. Let one be a small edit, one a bold rewrite, one much shorter.
{"pattern": "what the misses have in common, two sentences", "versions": ["...", "...", "..."]}'''


def batches(rows, rounds, seen, checked):
    """For every round other cases to learn from and other cases to check on."""
    rows = sorted(rows, key=lambda r: r['case']); random.Random(29).shuffle(rows)
    size = seen + checked
    return [(rows[n * size:n * size + seen], rows[n * size + seen:(n + 1) * size]) for n in range(rounds) if len(rows) >= (n + 1) * size]


def examples(rows, moves, scores, wanted, count):
    picked = [r for r in rows if scores.get(r['case']) in wanted][:count]
    return '\n'.join(json.dumps({'situation': r['situation'], 'agent': moves[r['case']], 'what helped': r['way_out']}, ensure_ascii=False) for r in picked) or 'none'


def winner(totals, sure=1.6, least=30):
    """The first is the present one; another must beat it by more than chance on enough of the same cases."""
    if len(totals[0]) < least: return 0
    best = max(range(len(totals)), key=lambda n: sum(totals[n]))
    differ = [a - b for a, b in zip(totals[best], totals[0])]
    spread = sum(d * d for d in differ) ** 0.5
    return best if best and spread and sum(differ) / spread >= sure else 0


def scored(verdicts, rows, tag, count):
    """Scores per version and case; a case that lacks an answer is left out for all."""
    out = [{} for _ in range(count)]
    for r in rows:
        order = theory.shuffled(range(count), f"{r['case']}{tag}")
        scores = ((verdicts.get(f"judge.{r['case']}.{tag}") or {}).get('value') or {}).get('scores') or []
        if len(scores) == count and all(type(s) is int and 0 <= s <= 2 for s in scores):
            for version, value in zip(order, scores): out[version][r['case']] = value
    return out


def edits(answer):
    """What the editor wrote: the pattern and the versions, None where the answer has no usable version."""
    value = (answer or {}).get('value')
    versions = value.get('versions') if isinstance(value, dict) else None
    versions = [v.strip() + '\n\n' for v in versions if isinstance(v, str) and v.strip()] if isinstance(versions, list) else []
    return (value.get('pattern'), versions) if versions else None


class Lab:
    """The effects: asks through ask.py and keeps every answer in DIR/evolve."""
    def __init__(self, root, agent, judge):
        self.root, self.agent, self.judge = os.path.join(root, 'evolve'), agent, judge
        os.makedirs(self.root, mode=0o700, exist_ok=True)
        load = lambda name: json.load(open(os.path.join(root, name)))
        parts, index, readings = load('split.json'), {s['id']: s for s in load('s/index.json')}, theory.answers(root, 'read')
        records = {k: open(os.path.join(root, 's', k + '.txt')).read() for keys in parts.values() for k in keys}
        pick = lambda names: list(theory.unfinished(theory.cases(parts, readings, index, names), records))
        self.learn, self.held = pick(('both', 'opus', 'sonnet')), pick(('held',))
        self.records = {r['case']: record for r, record in self.learn + self.held}

    def run(self, name, jobs):
        path = os.path.join(self.root, name + '.jsonl')
        with open(path, 'w') as f: f.writelines(json.dumps(j, ensure_ascii=False) + '\n' for j in jobs)
        ask.main(path, os.path.join(self.root, name), '10')
        return theory.answers(self.root, name)

    def forget(self, name, job_id):
        path = os.path.join(self.root, name, job_id + '.json')
        if os.path.exists(path): os.replace(path, path + '.old')

    def trial(self, tag, rows, versions):
        jobs = [theory.job(f"try.{r['case']}.{n}", self.agent, theory.WORKER, theory.GO_ON % {'help': v, 'record': self.records[r['case']]}) for r in rows for n, v in enumerate(versions)]
        got = self.run(tag + '-try', jobs)
        moves = [{r['case']: move for r in rows if (move := theory.proposed(got, f"try.{r['case']}.{n}"))} for n in range(len(versions))]
        asks = []
        for r in rows:
            order = theory.shuffled(range(len(versions)), f"{r['case']}{tag}")
            if all(r['case'] in moves[n] for n in order):
                shown = '\n'.join(f"{i + 1}. {moves[n][r['case']]}" for i, n in enumerate(order))
                asks.append(theory.job(f"judge.{r['case']}.{tag}", self.judge, theory.JUDGE, theory.JUDGING % {'situation': r['situation'], 'way_out': r['way_out'], 'moves': shown, 'count': len(order)}))
        return moves, scored(self.run(tag + '-judge', asks), rows, tag, len(versions))


def main(root, rounds='3', agent='gpt-6-luna', judge='gpt-6.1-terra', editor='opus'):
    os.umask(0o077); lab = Lab(root, agent, judge); best = theory.METHOD
    for n, (seen, check) in enumerate(batches([r for r, _ in lab.learn], int(rounds), 40, 80)):
        moves, scores = lab.trial(f'r{n}a', seen, [best])
        prompt = EDIT % {'method': best, 'misses': examples(seen, moves[0], scores[0], (0,), 14), 'hits': examples(seen, moves[0], scores[0], (2,), 5), 'limit': 1400}
        edited = edits(lab.run(f'r{n}edit', [theory.job('edit', editor, theory.FOUNDER, prompt, 'high')]).get('edit'))
        if not edited:
            lab.forget(f'r{n}edit', 'edit'); print(json.dumps({'round': n, 'stopped': 'the editor gave no usable version; run again to ask it anew'}), flush=True)
            break
        pattern, versions = edited[0], [best] + edited[1]
        _, scores = lab.trial(f'r{n}b', check, versions)
        whole = [c for c in scores[0] if all(c in s for s in scores)]
        totals = [[s[c] for c in whole] for s in scores]; won = winner(totals)
        print(json.dumps({'round': n, 'cases': len(whole), 'means': [round(sum(t) / max(len(t), 1), 3) for t in totals], 'won': won, 'pattern': pattern}, ensure_ascii=False), flush=True)
        best = versions[won]
        with open(os.path.join(lab.root, f'best{n}.md'), 'w') as f: f.write(best)
    held = [r for r, _ in lab.held]
    _, scores = lab.trial('held', held, ['', theory.METHOD, best])
    whole = [c for c in scores[0] if all(c in s for s in scores)]
    print(json.dumps({'held': len(whole), 'none, first, best': [round(sum(s[c] for c in whole) / len(whole), 3) for s in scores] if whole else 'no complete answers'}), flush=True)


if __name__ == '__main__': main(*sys.argv[1:])
