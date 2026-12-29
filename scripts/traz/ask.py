#!/usr/bin/env python3
"""Ask Claude many small questions without tools, one answer file each.

usage: ask.py JOBS.jsonl OUT_DIR [PARALLEL]
A job is {"id", "model", "effort", "system", "prompt"}. An answer that is
already there is not asked again, so an interrupted run just goes on.
"""
import collections, concurrent.futures, json, os, re, subprocess, sys, threading, time


def command(job):
    return ['claude', '-p', '--model', job['model'], '--effort', job.get('effort') or 'medium', '--system-prompt', job['system'],
            '--tools', '', '--strict-mcp-config', '--setting-sources', '', '--disable-slash-commands', '--no-session-persistence', '--output-format', 'json']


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


def record(job, answer):
    usage = answer.get('modelUsage') or {}
    return {'id': job['id'], 'asked': job['model'], 'effort': job.get('effort') or 'medium', 'model': next(iter(usage), None),
            'cost': answer.get('total_cost_usd'), 'ms': answer.get('duration_ms'), 'value': parsed(str(answer.get('result', ''))), 'text': answer.get('result')}


def ask(job, out, stop, empty):
    path = os.path.join(out, job['id'] + '.json')
    if os.path.exists(path): return 'kept'
    for attempt in range(3):
        if stop.is_set(): return 'stopped'
        try:
            done = subprocess.run(command(job), input=job['prompt'], capture_output=True, text=True, timeout=900, cwd=empty)
            answer = json.loads(done.stdout)
        except (subprocess.TimeoutExpired, ValueError): answer = {'is_error': True, 'result': 'no answer'}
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
