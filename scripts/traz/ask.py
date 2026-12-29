#!/usr/bin/env python3
"""Ask a model many small questions without tools, one answer file each.

usage: ask.py JOBS.jsonl OUT_DIR [PARALLEL]
A job is {"id", "model", "effort", "system", "prompt"}. The answer to the
very same job is not asked for again, so an interrupted run just goes on. GPT models are asked
through the gateway of OpenCode's own configuration, all others through `claude -p`.
"""
import collections, concurrent.futures, hashlib, json, os, re, subprocess, sys, threading, time, urllib.error, urllib.request


def command(job):
    return ['claude', '-p', '--model', job['model'], '--effort', job.get('effort') or 'medium', '--system-prompt', job['system'],
            '--tools', '', '--strict-mcp-config', '--setting-sources', '', '--disable-slash-commands', '--no-session-persistence', '--output-format', 'json']


def provider(config, name='opencodex'):
    """Address and key of the gateway in the text of opencode.jsonc."""
    part = config[config.index(f'"{name}"'):]
    return tuple(re.search(rf'"{key}"\s*:\s*"([^"]+)"', part)[1] for key in ('baseURL', 'apiKey'))


def gateway_body(job):
    return {'model': job['model'], 'instructions': job['system'], 'input': [{'role': 'user', 'content': [{'type': 'input_text', 'text': job['prompt']}]}],
            'reasoning': {'effort': job.get('effort') or 'medium'}, 'store': False, 'stream': True}


def gateway_answer(lines):
    """The finished answer in a stream of events, in the shape `claude -p` gives."""
    text, model, usage, error = [], None, {}, None
    for line in lines:
        if not line.startswith('data: {'): continue
        event = json.loads(line[6:]); kind = event.get('type')
        if kind == 'response.output_text.delta': text.append(event['delta'])
        if kind == 'response.completed': model, usage = event['response'].get('model'), event['response'].get('usage')
        if kind in ('response.failed', 'error'): error = json.dumps(event)[:300]
    return {'is_error': bool(error) or model is None, 'result': error or ''.join(text), 'modelUsage': {model: usage} if model else {}}


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """A redirect would carry the key to another address; it counts as an error instead."""
    def redirect_request(self, *_): return None


def through_gateway(job):
    url, key = provider(open(os.path.expanduser('~/.config/opencode/opencode.jsonc')).read())
    if key.startswith('{file:'): key = open(key[6:-1]).read().strip()
    request = urllib.request.Request(url + '/responses', json.dumps(gateway_body(job)).encode(), {'Authorization': 'Bearer ' + key, 'Content-Type': 'application/json', 'User-Agent': 'traz'})
    try:
        with urllib.request.build_opener(NoRedirect).open(request, timeout=600) as answer: return gateway_answer(line.decode('utf-8', 'replace') for line in answer)
    except urllib.error.HTTPError as error: return {'is_error': True, 'api_error_status': error.code, 'result': error.read().decode('utf-8', 'replace')[:300]}
    except OSError as error: return {'is_error': True, 'result': repr(error)}


def through_claude(job, empty):
    done = subprocess.run(command(job), input=job['prompt'], capture_output=True, text=True, timeout=900, cwd=empty)
    return json.loads(done.stdout)


def parsed(text):
    """The JSON object in an answer, also inside a code fence or after a sentence."""
    start = text.find('{')
    if start < 0: return None
    try: return json.JSONDecoder().raw_decode(text[start:])[0]
    except ValueError: return None


def limited(answer):
    """A used-up limit: every further question would fail in the same way."""
    text = str(answer.get('result', ''))
    return bool(answer.get('is_error')) and (answer.get('api_error_status') == 429 or bool(re.search(r'(usage|session|weekly) limit|limit reached', text, re.I)))


def mark(job):
    """Tells one job from another with the same id: other words, another model."""
    return hashlib.sha256(json.dumps([job['model'], job.get('effort') or 'medium', job['system'], job['prompt']]).encode()).hexdigest()


def record(job, answer):
    usage = answer.get('modelUsage') or {}
    return {'id': job['id'], 'mark': mark(job), 'asked': job['model'], 'effort': job.get('effort') or 'medium', 'model': next(iter(usage), None),
            'cost': answer.get('total_cost_usd'), 'ms': answer.get('duration_ms'), 'value': parsed(str(answer.get('result', ''))), 'text': answer.get('result')}


def ask(job, out, stop, empty):
    path = os.path.join(out, job['id'] + '.json')
    if os.path.exists(path):
        with open(path) as f: old = json.load(f)
        if old.get('mark') == mark(job): return 'kept'
        os.replace(path, path + '.old')  # the answer to another question must not be read as this one's
    for attempt in range(3):
        if stop.is_set(): return 'stopped'
        try:
            answer = through_gateway(job) if job['model'].startswith('gpt') else through_claude(job, empty)
        except (subprocess.TimeoutExpired, ValueError): answer = {'is_error': True, 'result': 'no answer'}
        except OSError as error: return 'failed: ' + str(error)[:120]  # no program or no key file: the jobs of the other provider go on
        if limited(answer): stop.set(); return 'limit'
        result = record(job, answer)
        if not answer.get('is_error') and result['value'] is not None:
            with open(path + '.part', 'w') as f: json.dump(result, f, ensure_ascii=False)
            os.replace(path + '.part', path)
            return 'done'
        time.sleep(5 * (attempt + 1))
    return 'failed: ' + str(answer.get('result'))[:120]


def main(jobs_path, out, parallel='8'):
    os.umask(0o077); os.makedirs(out, exist_ok=True)
    empty = os.path.join(os.path.dirname(os.path.abspath(out)), 'empty'); os.makedirs(empty, exist_ok=True)
    jobs = [json.loads(line) for line in open(jobs_path)]
    stop, counts, started = threading.Event(), collections.Counter(), time.time()
    with concurrent.futures.ThreadPoolExecutor(int(parallel)) as pool:
        for n, state in enumerate(pool.map(lambda j: ask(j, out, stop, empty), jobs), 1):
            counts[state] += 1
            if n % 20 == 0 or n == len(jobs): print(n, 'of', len(jobs), dict(counts), round(time.time() - started), 's', flush=True)


if __name__ == '__main__': main(*sys.argv[1:])
