import { execFileSync } from 'node:child_process';
import { afterEach, expect, test, vi } from 'vitest';
import main, { iso, on } from '../crates/herder/workflows/daily-check.js';

afterEach(() => vi.unstubAllGlobals());
test('one item per open fault, independent probes and a letter even on recovery', async () => {
  expect(on.cron).toBe('0 6 * * *');
  let time = 1800000000000, broken = true;
  const tasks: any[] = [], letters: any[] = [], saved = new Map();
  vi.stubGlobal('now', async () => time);
  vi.stubGlobal('state', { get: (k: string) => saved.get(k), set: (k: string,v: any) => saved.set(k,v) });
  vi.stubGlobal('exec', async ({argv}: any) => {
    if (argv.length !== 7) return {exitCode:0, stdout:argv[0] === 'ps' ? '2 1024 3600' : '100'};
    const wake = {type:'wake', atMs:time, from:'test', upTo:1};
    const input = [JSON.stringify({...wake, failed:true}), '\0'.repeat(890), JSON.stringify(wake)].join('\n');
    const script = argv[5].replace("root.glob('*.jsonl')", '[root]').replace('path.open()', 'sys.stdin').replace('assert root.is_dir()', '');
    return {exitCode:0, stdout:execFileSync('python3', ['-c',script,argv[6]], {input,encoding:'utf8'})};
  });
  const mesh = vi.fn(async () => ({host_status:{local:{state:'done'}}}));
  vi.stubGlobal('mcp', mesh);
  vi.stubGlobal('herder', async (name: string, args: any) => {
    if (name === 'session_list' && broken) throw Error('timeout');
    if (name === 'goal_list') return {tasks};
    if (name === 'goal_set') tasks.push({...args,from:args.me,at:new Date(time).toISOString()});
    if (name === 'mailbox_post') letters.push(args);
    if (name === 'workflow_runs') return {runs:[{state:'completed',created_at_ms:time,updated_at_ms:time,metadata:{workflow:'nightly-live-path'},result:{check:{kind:'ok'}}}]};
    return {};
  });
  await main();
  expect(tasks).toMatchObject([{topic:'agent-herder',size:'M',gain:'upkeep',text:expect.stringContaining('session_list')}]);
  time += 86400000;
  await main();
  expect(tasks).toHaveLength(1);
  tasks.length = 0;
  broken = false;
  time += 86400000;
  await main();
  expect(tasks).toHaveLength(0);
  expect(mesh).toHaveBeenCalledTimes(3);
  expect(letters).toHaveLength(3);
  expect(letters[2]).toMatchObject({tag:'question',to:['coordinator@agent-herder'],text:expect.stringContaining('faults: none')});
});

test('iso writes the same time as Date, leap days and year ends included', () => {
  for (const at of ['1970-01-01T00:00:00.000Z','2000-02-29T23:59:59.999Z','2026-12-31T21:00:00.007Z','2027-01-01T00:00:00.000Z','2028-02-29T06:05:04.030Z','2028-03-01T00:00:00.000Z','2100-02-28T12:00:00.000Z','2100-03-01T12:00:00.000Z'])
    expect(iso(Date.parse(at))).toBe(at);
});
