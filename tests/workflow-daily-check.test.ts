import { afterEach, expect, test, vi } from 'vitest';
import main, { continuation, iso, on, reason, superseded } from '../crates/herder/workflows/daily-check.js';

afterEach(() => vi.unstubAllGlobals());
test('one item per open fault, independent probes and a letter even on recovery', async () => {
  expect(on.cron).toBe('0 6 * * *');
  let time = 1800000000000, broken = true;
  const tasks: any[] = [], letters: any[] = [], saved = new Map();
  vi.stubGlobal('now', async () => time);
  vi.stubGlobal('state', { get: (k: string) => saved.get(k), set: (k: string,v: any) => saved.set(k,v) });
  vi.stubGlobal('exec', async ({argv}: any) => ({exitCode:0, stdout:argv[0] === 'ps' ? '2 1024 3600' : argv.length === 7 ? '{"failed":{},"unconfirmed":0}' : '100'}));
  vi.stubGlobal('sleep', async () => null);
  const mesh = vi.fn(async () => ({host_status:[{host_id:'local',ok:true,state:'ok'}]}));
  vi.stubGlobal('mcp', mesh);
  vi.stubGlobal('herder', async (name: string, args: any) => {
    if (name === 'session_list' && broken) throw Error('timeout');
    if (name === 'goal_list') return {tasks};
    if (name === 'goal_set') tasks.push({...args,from:args.me,at:new Date(time).toISOString()});
    if (name === 'mailbox_post') letters.push(args);
    if (name === 'workflow_list') return {workflows:[]};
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

test('an error reaches the worker without addresses and keys', () => {
  expect(reason(Error('refused: source_unavailable'))).toBe('refused: source_unavailable');
  expect(reason('HTTP 401 for https://host/mcp?token=abc Bearer abc.def x-api-key: abc gptk_12_34'))
    .toBe('HTTP 401 for <url> Bearer <cut> x-api-key: <cut> gptk_<cut>');
  expect(reason('x'.repeat(999))).toHaveLength(300);
});

test('an unfinished answer names the id of its continuation', () => {
  const code = 'return await mcp.call("t", "search", {"bezhands_continue":{"id":"q_7a-2"}})';
  expect(continuation({status:'working',next_call:{name:'exec',arguments:{code}}})).toBe('q_7a-2');
  for (const r of [{status:'working'}, {state:'done',host_status:{}}, undefined]) expect(continuation(r)).toBeUndefined();
});

test('a failed run is history when a newer one took its place or its workflow is gone', () => {
  const saved = new Set(['w']), failed = {id:'1',state:'failed'};
  for (const [run,name,latest,expected] of [
    [failed,'w',{id:'1'},false], [failed,'w',{id:'2'},true], [failed,'gone',{id:'1'},true],
    [failed,'autopilot-ask',{id:'1'},false], [{id:'1',state:'running'},'gone',{id:'2'},false],
  ] as any) expect(superseded(run,name,latest,saved), name).toBe(expected);
});
