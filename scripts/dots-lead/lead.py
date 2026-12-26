#!/usr/bin/env python3
"""Stand-in lead for pro100-dot while Claude is silent. Workflow `dots-lead` calls `pick`, asks
ChatGPT Instant, then calls `send` with its answer. Decisions are pure functions; I/O is at the end.
Undo: disable the workflow's automation. Tests: python3 -m unittest test_lead."""
import datetime, fcntl, json, os, re, subprocess, sys, urllib.request
H = os.path.expanduser('~'); HOME = H + '/.local/share/agent-herder/dots-lead/'
TOPIC = H + '/.local/state/agent-herder/channels/topics/roadmap.jsonl'
REPO = 'megamen32/agent-herder'
ME, DOT = 'instant-lead', 'pro100-dot'
QUIET_S, OLD_S = 15 * 60, 4 * 3600

def posts(lines):
    out = []
    for line in lines:
        try: j = json.loads(line)
        except ValueError: continue
        if isinstance(j, dict) and j.get('type', 'post') == 'post' and j.get('text') and j.get('from'):
            out.append({**j, 'n': len(out) + 1})
    return out

def epoch(iso): return datetime.datetime.fromisoformat(iso.replace('Z', '+00:00')).timestamp()

def waiting(rows, handled, now):
    """The Dot's newest letter if nobody answered it for a quarter of an hour, else None."""
    own = [j for j in rows if j['from'].startswith(DOT)]
    if not own: return None
    last = own[-1]
    answered = any(j['n'] > last['n'] and not j['from'].startswith(DOT)
                   and (j.get('replyTo') == last['n'] or DOT in (j.get('to') or [])) for j in rows)
    age = now - epoch(last['at'])
    return None if answered or last['n'] in handled or age < QUIET_S or age > OLD_S else last

def about_pr(text):
    """Whether the letter hands over a PR: judging one needs the code, so it stays with Claude."""
    return bool(re.search(r'\bPR\s?#?\d+|/pull/\d+|\bREADY\b|\bDRAFT\b|review', text, re.I))

def pr_numbers(text): return sorted({int(n) for n in re.findall(r'(?:PR\s?#?|/pull/|#)(1\d{3})\b', text)})[-3:]

def parse(raw):
    """The answer as {action, text, why}; anything unclear is 'claude', never a letter."""
    body = re.sub(r'</?escape>', '', raw).replace('ГОТОВО', '').strip()
    a, b = body.find('{'), body.rfind('}')
    try: got = json.loads(body[a:b + 1])
    except ValueError: return {'action': 'claude', 'text': '', 'why': 'answer is not JSON'}
    if not isinstance(got, dict) or got.get('action') not in ('reply', 'none', 'claude'):
        return {'action': 'claude', 'text': '', 'why': 'unknown action'}
    return {'action': got['action'], 'text': str(got.get('text') or '').strip(), 'why': str(got.get('why') or '')}

OFF_LIMITS = re.compile(r'\b(merge|deploy|restart|roll ?out|accepted|approved?|lgtm|delete|password|secret|token)\b|enough coverage|coverage is enough|mark (it )?ready', re.I)

def letter(answer, pr):
    """The text to post, or None with a reason."""
    text = answer['text']
    if answer['action'] != 'reply': return None, answer['action'] + ': ' + answer['why']
    if not text or len(text) > 1500: return None, 'empty or too long'
    if OFF_LIMITS.search(text): return None, 'touches what Instant may not decide'
    head = 'The review of your PR comes from Claude separately; do not wait for it.\n' if pr else ''
    return head + text + '\n(ChatGPT Instant, standing in while Claude is silent. It sees letters, not code; a later letter from Claude wins.)', 'reply'

RULES = '''You stand in for the lead of one worker, a ChatGPT agent called "pro100-dot". It writes code in GitHub repositories of one owner and reports by letter. The only waste is when it stands still or polishes. The real lead is away. Your job: read its newest letter and decide what it gets back.

- You cannot see any code. Never judge a PR, never say that tests or coverage are enough, never tell it to merge, deploy, restart or delete anything.
- One request, in the first line. Plain English, under 110 words. Use only names, files and numbers that stand below; never invent any.
- If its next work is not clear, name one item from UNFINISHED ITEMS that no letter below already covers, and that a user would notice.
- If it hardens for rare cases or surveys instead of building, say "last round" and name what to do next.
- If it asks to approve something easy to undo inside its own code, say yes.
- Choose "claude" when the answer needs the code, a dispute, or anything you cannot see. Choose "none" when the worker clearly has its next work and a reply would add nothing. When in doubt choose "none".
%s
Answer with one JSON object and nothing else around it, then a last line with the single word ГОТОВО:
{"action":"reply" | "none" | "claude", "text":"the letter, empty unless action is reply", "why":"one sentence"}
'''

def question(rows, last, facts, items):
    pr = '- This letter hands over a PR. The review comes from someone else. Your letter may only give it the next work.\n' if about_pr(last['text']) else ''
    talk = [j for j in rows if j['n'] < last['n'] and (j['from'].startswith(DOT) or DOT in (j.get('to') or []))][-8:]
    out = RULES % pr + '\nFACTS checked by a program just now:\n' + (facts or 'none') + '\n\nUNFINISHED ITEMS:\n' + items[:2500] + '\n\nEARLIER LETTERS, oldest first:\n'
    for j in talk: out += '\n#%d from %s:\n%s\n' % (j['n'], 'worker' if j['from'].startswith(DOT) else 'lead', redact(j['text'])[:800])
    return (out + '\nNEWEST LETTER, answer this one: #%d from worker:\n%s\n' % (last['n'], redact(last['text'])[:2200]))[:13500]

def redact(t):
    t = re.sub(r'\b(gptk_|ghp_|gho_|github_pat_|sk-|xox[a-z]-|eyJ)[A-Za-z0-9_\-.]{8,}', '[REDACTED]', t)
    return re.sub(r'(?i)\b(password|passwd|token|secret|пароль)(\s*[=:]\s*)\S+', r'\1\2[REDACTED]', t)

def record(last, text, now):
    at = datetime.datetime.fromtimestamp(now, datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%S.000Z')
    return {'type': 'post', 'from': ME, 'at': at, 'id': 'il-%d' % last['n'], 'nonce': 'il-%d' % last['n'], 'to': [DOT], 'replyTo': last['n'], 'tag': 'report', 'text': text}

# ---- edges ----
def get(url):
    with urllib.request.urlopen(urllib.request.Request(url, headers={'User-Agent': 'dots-lead'}), timeout=15) as r: return r.read().decode()

def load():
    try: return json.load(open(HOME + 'state.json'))
    except (OSError, ValueError): return {'handled': [], 'log': []}

def save(s):
    s['handled'] = s['handled'][-200:]; s['log'] = s['log'][-200:]
    json.dump(s, open(HOME + 'state.tmp', 'w'), ensure_ascii=False, indent=1); os.replace(HOME + 'state.tmp', HOME + 'state.json')

def facts_of(text):
    out = []
    for n in pr_numbers(text):
        try:
            p = json.loads(subprocess.run(['gh', 'api', 'repos/%s/pulls/%d' % (REPO, n)], capture_output=True, timeout=20, check=True).stdout)
            out.append('PR %d: %s%s%s' % (n, 'merged' if p.get('merged') else p['state'], ', draft' if p.get('draft') else '', ', conflict' if p.get('mergeable') is False else ''))
        except Exception as e: out.append('PR %d: not readable (%s)' % (n, type(e).__name__))
    return '\n'.join(out)

def items_now():
    try: road = get('https://raw.githubusercontent.com/%s/main/ROADMAP.md' % REPO)
    except Exception: return 'not readable now'
    return '\n'.join(l[:1300] for l in road.splitlines() if l.startswith('- [ ]') and '#761' in l)

def main(cmd, now):
    rows = posts(open(TOPIC)); s = load(); last = waiting(rows, s['handled'], now)
    if cmd == 'pick':
        if last: print(question(rows, last, facts_of(last['text']), items_now()))
        return
    n = int(sys.argv[2]) if len(sys.argv) > 2 else None
    raw = sys.stdin.read()
    if not last or (n and last['n'] != n): print('nobody waits any more'); return
    answer = parse(raw); text, why = letter(answer, about_pr(last['text']))
    s['handled'].append(last['n']); s['log'].append({'letter': last['n'], 'answer': answer, 'sent': bool(text) and cmd == 'send', 'why': why}); save(s)
    if text and cmd == 'send':
        with open(TOPIC, 'a') as f:
            fcntl.flock(f, fcntl.LOCK_EX); f.write(json.dumps(record(last, text, now), ensure_ascii=False) + '\n')
    print('#%d %s' % (last['n'], why))

if __name__ == '__main__':
    os.makedirs(HOME, exist_ok=True)
    main(sys.argv[1], datetime.datetime.now(datetime.timezone.utc).timestamp())
