#!/usr/bin/env python3
"""Cuts the stretch with the most trouble out of copied agent sessions and masks what looks like a key.

  stretch.py pick OUT COUNT PER_HARNESS   look at the newest PER_HARNESS sessions of each harness, write the COUNT best stretches to OUT/<n>.txt
"""
import collections, hashlib, json, math, os, random, re, sqlite3, subprocess, sys
from concurrent.futures import ProcessPoolExecutor

ROOT = '/srv/storage/archives/agent-sessions/'
HERE = os.path.dirname(os.path.abspath(__file__))
SHAPE_FILES = [HERE + '/found_key_shapes.json', HERE + '/../../crates/herder/src/application/found_key_shapes.json']
SHAPES = [re.compile(s['re']) for s in json.load(open(next(p for p in SHAPE_FILES if os.path.exists(p))))]
PAIR = re.compile(r'''(?i)((?:[\w-]*(?:passw(?:or)?d|passwd|secret|token|api[_-]?key|authorization|cookie|passphrase|пароль|credential)[\w-]*)\\*["']?\s*(?:[:=]|\s-p\s)\s*\\*["']?)([^\s"',;)}\]\\]{6,})''')
BASIC = re.compile(r'(?i)\b(basic|bearer)\s+[A-Za-z0-9+/._~=-]{8,}')
CLI = re.compile(r'''(?i)(sshpass\s+-p\s*|\s(?:-u|--user)\s+["']?[^\s:"']+:|echo\s+(?=[^|\n]*\|\s*sudo\s+-S)|(?:password|пароль)\s+(?:is|это|—|-)\s+)["']?[^\s"'|]{4,}["']?''')
URLPW = re.compile(r'(://[^/\s:@]+:)[^@\s/]+@')
MAIL = re.compile(r'[\w.+-]+@[\w-]+\.[\w.-]+')
PHONE = re.compile(r'\+\d[\d ()-]{8,}\d')
LONG = re.compile(r'(?<![\w/.-])[A-Za-z0-9_+=-]{28,}(?![\w/.-])')
FIX = re.compile(r'опять|снова не|не работает|не так|нет,|сломал|почему ты|я же (говорил|просил|сказал)|не то|верни|зачем ты|неправильно|wrong|again|still fail|check failed', re.I)
EXIT = re.compile(r'(?:exited with code|Exit code:?|exit_code"?:)\s*(\d+)')


def random_looking(t):
    if re.fullmatch(r'[0-9a-f]{28,}', t): return True
    kinds = sum(bool(re.search(k, t)) for k in ('[a-z]', '[A-Z]', '[0-9]'))
    shares = [t.count(c) / len(t) for c in set(t)]
    return kinds == 3 and -sum(p * math.log2(p) for p in shares) > 3.8


def mask(t):
    for shape in SHAPES: t = shape.sub('<key>', t)
    t = BASIC.sub(r'\1 <secret>', t); t = CLI.sub(r'\1<secret>', t)
    t = URLPW.sub(r'\1<secret>@', t); t = PAIR.sub(r'\1<secret>', t)
    t = PHONE.sub('<phone>', MAIL.sub('<mail>', t))
    t = LONG.sub(lambda m: '<id>' if random_looking(m[0]) else m[0], t)
    return re.sub(r'\b(?:\d{1,3}\.){3}\d{1,3}\b', '<ip>', t)


def cut(t, n, tail=False):
    """Shortens a text and masks it before, because a cut can part a secret from the word that gives it away."""
    t, room = (t or '').strip(), 4 * n + 500
    t = mask(t if len(t) <= 2 * room else t[:room] + '\n' + t[-room:])
    t = re.sub(r'\n{2,}', '\n', t)
    return t if len(t) <= n else ('…' + t[-n:] if tail else t[:n * 2 // 3] + ' … ' + t[-n // 3:])


def words(v):
    """The text inside whatever a harness stores as content."""
    if isinstance(v, str): return v
    if isinstance(v, list): return '\n'.join(filter(None, map(words, v)))
    if isinstance(v, dict): return words(v.get('text') or v.get('content') or v.get('output') or '')
    return ''


def ms(v):
    if isinstance(v, (int, float)): return int(v / 1000 if v > 1e14 else v)
    if isinstance(v, str):
        import datetime
        try: return int(datetime.datetime.fromisoformat(v.replace('Z', '+00:00')).timestamp() * 1000)
        except ValueError: pass
    return None


def tool(name, what, out, failed):
    what = what if isinstance(what, str) else json.dumps(what, ensure_ascii=False)
    if failed: return (6, 'FAILED ' + str(name), cut(what, 260) + ' => ' + cut(out, 420, True))
    return (1, 'ok ' + str(name), cut(what, 130) + (' => ' + cut(out, 90, True) if out else ''))


def failing(out):
    found = EXIT.search(out[:400] or '')
    return bool(found and found[1] != '0')


def injected(text):
    return re.match(r'\s*(<environment_context|<system-reminder|<user_instructions|# AGENTS|<permissions|<command-|<local-command|Caveat:|<task-notification)', text or '')


def claude(rows):
    calls = {}
    for r in rows:
        if r.get('isSidechain') or r.get('isMeta') or r.get('type') not in ('user', 'assistant'): continue
        content = (r.get('message') or {}).get('content'); at = ms(r.get('timestamp'))
        for p in [{'type': 'text', 'text': content}] if isinstance(content, str) else content or []:
            k = p.get('type')
            if k == 'text' and r['type'] == 'user' and not injected(p['text']): yield at, 9, 'USER', p['text']
            elif k == 'text' and r['type'] == 'assistant': yield at, 4, 'AGENT', p['text']
            elif k == 'tool_use': calls[p['id']] = (p['name'], (p.get('input') or {}).get('command') or p.get('input'))
            elif k == 'tool_result':
                name, what = calls.get(p.get('tool_use_id'), ('tool', ''))
                yield (at, *tool(name, what, words(p.get('content')), p.get('is_error')))


def codex(rows):
    calls = {}
    for r in rows:
        p = r.get('payload') or {}; at = ms(r.get('timestamp')); k = p.get('type')
        if r.get('type') != 'response_item': continue
        if k == 'message':
            text = words(p.get('content'))
            if p.get('role') == 'user' and not injected(text): yield at, 9, 'USER', text
            elif p.get('role') == 'assistant': yield at, 4, 'AGENT', text
        elif k in ('function_call', 'custom_tool_call', 'local_shell_call'):
            calls[p.get('call_id')] = (p.get('name') or k, p.get('arguments') or p.get('input') or p.get('action') or '')
        elif k in ('function_call_output', 'custom_tool_call_output'):
            name, what = calls.get(p.get('call_id'), ('tool', '')); out = words(p.get('output'))
            yield (at, *tool(name, what, out, failing(out)))


def codex_history(rows):
    for r in rows:
        if r.get('table') != 'thread_items': continue
        row = r['row']; at = ms(row.get('created_at_ms')); i = row.get('item_json')
        i = json.loads(i) if isinstance(i, str) else i or {}
        k = i.get('type')
        if k == 'userMessage':
            if not injected(words(i.get('content'))): yield at, 9, 'USER', words(i.get('content'))
        elif k == 'agentMessage': yield at, 4, 'AGENT', i.get('text')
        elif k == 'commandExecution':
            yield (at, *tool('shell', i.get('command') or '', i.get('aggregatedOutput') or '', i.get('exitCode') not in (0, None)))
        elif k in ('mcpToolCall', 'dynamicToolCall', 'fileChange'):
            bad = i.get('error') or i.get('status') == 'failed'
            yield (at, *tool(i.get('tool') or k, i.get('arguments') or [c.get('path') for c in i.get('changes') or []], words(i.get('error') or i.get('result')), bad))


def opencode(rows):
    roles, parts, new = {}, [], collections.defaultdict(list)
    heads = []
    for r in rows:
        t, row = r.get('table'), r.get('row') or {}
        data = row.get('data'); data = json.loads(data) if isinstance(data, str) and data[:1] == '{' else data
        if not isinstance(data, dict): continue
        if t == 'message': roles[row['id']] = data.get('role')
        elif t == 'part': parts.append((ms(row.get('time_created')), row.get('message_id'), data.get('type'), data))
        elif t == 'session_message': heads.append((row.get('seq') or 0, row.get('id'), row.get('type'), data, row.get('time_created')))
        elif t == 'session_part': new[row.get('message_id')].append((row.get('ordinal') or 0, row.get('type'), data))
    def part(at, role, k, p):
        if k == 'text' and not p.get('synthetic'):
            text = p.get('text') or ''
            if role != 'user': return at, 4, 'AGENT', text
            return None if injected(text) else (at, 9, 'USER', text)
        if k == 'tool':
            st = p.get('state') or {}; inp = st.get('input') or {}
            what = (inp.get('command') if isinstance(inp, dict) else None) or inp
            code = (st.get('metadata') or {}).get('exit')
            out = words(st.get('error') or st.get('output') or st.get('content'))
            return (at, *tool(p.get('tool') or p.get('name'), what, out, st.get('status') == 'error' or code not in (0, None)))
    # After a move to the new tables a message can stand in both; the new copy counts.
    moved = {mid for _, mid, t, _, _ in heads if t in ('user', 'assistant')}
    for at, mid, k, p in sorted((x for x in parts if x[1] not in moved), key=lambda x: x[0] or 0):
        e = part(at, roles.get(mid), k, p)
        if e: yield e
    for _, mid, t, m, created in sorted(heads, key=lambda x: x[0]):
        at = ms(created or (m.get('time') or {}).get('created'))
        if t == 'user' and not injected(m.get('text')): yield at, 9, 'USER', m.get('text') or ''
        elif t == 'assistant':
            inside = [(n, p.get('type'), p) for n, p in enumerate(m.get('content') or []) if isinstance(p, dict)] if isinstance(m.get('content'), list) else []
            for _, k, p in inside + sorted(new[mid], key=lambda x: x[0]):
                e = part(at, 'assistant', k, p)
                if e: yield e


READERS = {'claude': claude, 'codex': codex, 'codex-history': codex_history, 'opencode': opencode, 'zcode': opencode, 'herder': opencode}


def trouble(events):
    failed = [e for e in events if e[1] == 6]
    # The same failure ten times in a row is one difficulty.
    kinds = len({re.sub(r'\W+', '', e[3][:80]) for e in failed})
    return kinds + 4 * sum(1 for e in events[1:] if e[1] == 9 and FIX.search(e[3][:1500]))


def window(events, size=110):
    """The steps with the most trouble that still have room for a way out after it."""
    if len(events) <= size: return 0, len(events)
    best = (-1, 0)
    for a in range(0, len(events) - size + 1, 10):
        best = max(best, (trouble(events[a:a + size - 25]), -a))
    return -best[1], -best[1] + size


def digest(events, room=13000):
    a, b = window(events); first = next((e for e in events if e[1] == 9), None)
    part = events[a:b]; t0 = next((e[0] for e in events if e[0]), 0)
    users = [i for i, e in enumerate(part) if e[1] == 9]
    text = [cut(e[3], 2400 if i in users[:1] else 1100 if e[1] == 9 else 650) for i, e in enumerate(part)]
    size = lambda i: len(text[i]) + len(part[i][2]) + 18
    keep, room = set(), room
    for i in sorted(range(len(part)), key=lambda i: (-part[i][1], i)):
        if size(i) <= room: keep.add(i); room -= size(i)
    out, gap = [], 0
    if a and first: out.append('The first request of the session: ' + cut(first[3], 1200))
    for i, e in enumerate(part):
        if i not in keep: gap += 1; continue
        if gap: out.append(f'  (… {gap} steps left out)'); gap = 0
        out.append(f'[{a + i}] +{round(((e[0] or t0) - t0) / 60000)}min {e[2]}: {text[i]}')
    return a, b, '\n'.join(out)


def facts(rows):
    """The model, its effort and the folder, wherever a harness writes them."""
    found = {}
    for r in rows:
        p = r.get('payload') if isinstance(r.get('payload'), dict) else {}
        data = (r.get('row') or {}).get('data'); data = json.loads(data) if isinstance(data, str) and data[:1] == '{' else data
        data = data if isinstance(data, dict) else {}
        inner = data.get('model') if isinstance(data.get('model'), dict) else {}
        message = r.get('message') if isinstance(r.get('message'), dict) else {}
        for name, value in (('model', message.get('model') or p.get('model') or data.get('modelID') or inner.get('modelID') or inner.get('id')),
                            ('effort', p.get('effort') or inner.get('variant') or r.get('effort')), ('cwd', r.get('cwd') or p.get('cwd'))):
            if isinstance(value, str) and value != '<synthetic>': found.setdefault(name, collections.Counter())[value] += 1
    return {name: values.most_common(1)[0][0] for name, values in found.items()}


def load(harness, path):
    raw = subprocess.run(['zstd', '-dcq', ROOT + path], capture_output=True).stdout
    rows = []
    for line in raw.decode('utf-8', 'replace').splitlines():
        try: rows.append(json.loads(line))
        except ValueError: pass
    return [e for e in READERS[harness](rows) if e[3]], facts(rows)


def family(model):
    """Habits are shared inside a family more than between families."""
    known = re.search(r'claude|opus|sonnet|haiku|fable|gpt|codex|glm|minimax|deepseek|qwen|kimi|gemini', model.lower())
    name = known[0] if known else ('other' if model else 'unknown')
    return {'opus': 'claude', 'sonnet': 'claude', 'haiku': 'claude', 'fable': 'claude', 'codex': 'gpt'}.get(name, name)


def look(job):
    """One session: how much trouble its worst stretch has, and the stretch itself."""
    harness, host, key, path, meta = job
    try: events, seen = load(harness, path)
    except Exception as error: return {'key': key, 'error': repr(error)[:200]}
    if len(events) < 12 or not any(e[1] == 9 for e in events): return {'key': key, 'score': 0}
    a, b, text = digest(events); score = trouble(events[a:b])
    meta = json.loads(meta or '{}'); model = meta.get('model') or ''
    model = (re.search(r'"id":"([^"]+)', model) or [None, model])[1] if model else ''
    model = seen.get('model') or model; effort = seen.get('effort') or ''
    project = mask(os.path.basename((meta.get('cwd') or meta.get('directory') or seen.get('cwd') or '').rstrip('/')))
    head = f'Harness {harness}; project folder {project}; model {model or "?"}; effort {effort or "?"}; steps {a}-{b} of {len(events)}\n'
    return {'key': key, 'score': score, 'harness': harness, 'project': project, 'model': model, 'effort': effort, 'family': family(model), 'month': re.search(r'/(20\d\d-\d\d)/', path)[1], 'text': mask(head + text)}


def main():
    out, count = sys.argv[2], int(sys.argv[3]); os.makedirs(out, mode=0o700, exist_ok=True)
    db = sqlite3.connect('file:' + ROOT + 'index.sqlite?mode=ro', uri=True)
    rows = db.execute("select harness,host,key,path,meta,stored_bytes from sessions "
                      "where (harness<>'herder' and stored_bytes between 15000 and 4000000) "
                      "or (harness='herder' and stored_bytes <= 4000000 "
                      "and coalesce(json_extract(meta, '$.message_count'), 12) >= 12)").fetchall()
    dice = random.Random(29); dice.shuffle(rows)
    groups = collections.defaultdict(list)
    # The newest month first: rules for models nobody runs any more are worth little.
    month = lambda r: re.search(r'/(20\d\d-\d\d)/', r[3])[1]
    for r in sorted(rows, key=month, reverse=True): groups[r[0]].append(r[:5])
    print({k: len(v) for k, v in groups.items()}, flush=True)
    jobs = [r for g in groups.values() for r in g[:int(sys.argv[4])]]
    with ProcessPoolExecutor(4) as pool: seen = list(pool.map(look, jobs, chunksize=8))
    print('errors', collections.Counter(s['error'][:60] for s in seen if 'error' in s).most_common(5))
    good = sorted((s for s in seen if s.get('score', 0) >= 4), key=lambda s: -s['score'])
    print('looked', len(seen), 'with trouble', len(good), collections.Counter(s['harness'] for s in good))
    # Fair over model family and project: nobody gets a second place before the others had a first.
    turn = collections.Counter(); taken, first = [], set()
    for s in good:
        mark = hashlib.sha1(re.sub(r'\W+', '', s['text'].split('USER:')[1][:300] if 'USER:' in s['text'] else s['text'][:300]).encode()).hexdigest()
        if mark in first: continue
        first.add(mark); s['turn'] = (turn[s['family'], s['project']], dice.random()); turn[s['family'], s['project']] += 1; taken.append(s)
    taken = sorted(taken, key=lambda s: s['turn'])[:count]; dice.shuffle(taken)
    index = []
    for n, s in enumerate(taken):
        open(f'{out}/s{n:03}.txt', 'w').write(s['text']); index.append({k: s[k] for k in ('key', 'score', 'harness', 'project', 'model', 'effort', 'family', 'month')} | {'id': f's{n:03}'})
    json.dump(index, open(out + '/index.json', 'w'), ensure_ascii=False, indent=0)
    print('taken', len(taken), collections.Counter(s['harness'] for s in taken), collections.Counter(s['month'] for s in taken), collections.Counter((s['family'], s['model']) for s in taken).most_common(30), collections.Counter(s['project'] for s in taken).most_common(15), 'chars', sum(len(s['text']) for s in taken))


if __name__ == '__main__': main()
