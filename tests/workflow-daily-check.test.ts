import { afterEach, expect, test, vi } from 'vitest';
import main, { continuation, iso, jobCostLines, on, reason, superseded } from '../crates/herder/workflows/daily-check.js';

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
  for (const [raw,told] of [
    ['{"token":"s3cret","code":"E401"}', '{"token":"<cut>","code":"E401"}'],
    ['{\\"api_key\\": \\"s3cret\\", \\"code\\": 7}', '{\\"api_key\\": \\"<cut>\\", \\"code\\": 7}'],
    ['password=s3cret for a', 'password=<cut> for a'],
  ]) expect(reason(raw)).toBe(told);
  expect(reason('x'.repeat(999))).toHaveLength(300);
});

test('an unfinished answer names the id of its continuation', () => {
  const code = 'return await mcp.call("t", "search", {"bezhands_continue":{"id":"q_7a-2"}})';
  expect(continuation({status:'working',next_call:{name:'exec',arguments:{code}}})).toBe('q_7a-2');
  for (const r of [{status:'working'}, {state:'done',host_status:{}}, undefined]) expect(continuation(r)).toBeUndefined();
});

test('a failed run is history when a newer one took its place or its workflow is gone', () => {
  const saved = new Set(['w']), at = (id: string, created_at_ms: number) => ({id,created_at_ms}), failed = {...at('1',5),state:'failed'};
  for (const [run,name,others,expected] of [
    [failed,'w',[at('1',5)],false], [failed,'w',[at('2',6)],true], [failed,'gone',[at('1',5)],true], [failed,'w',[],false],
    // An older run that ended later proves nothing; behind it there can be a newer one.
    [failed,'w',[at('0',4)],false], [failed,'w',[at('0',4),at('2',6)],true],
    [failed,'autopilot-ask',[at('1',5)],false], [{...failed,state:'running'},'gone',[at('2',6)],false],
  ] as any) expect(superseded(run,name,others,saved), `${name} ${JSON.stringify(others)}`).toBe(expected);
});

test('only what the second look sees too is reported, with nothing left of the first', async () => {
  const time = 1800000000000, letters: any[] = [], items: any[] = [], notes = Array.from({length:30}, (_,n) => ({id:`w${n}`,state:'blocked',note:'waits',at:'2020'}));
  let looks = 0, pauses = 0, searches = 0;
  vi.stubGlobal('now', async () => time);
  vi.stubGlobal('state', { get: () => ({tools:88}), set: () => 0 });
  vi.stubGlobal('exec', async ({argv}: any) => ({exitCode:0, stdout:argv[0] === 'ps' ? '2 1024 3600' : argv.length === 7 ? '{"failed":{},"unconfirmed":0}' : looks++ ? '88' : '40'}));
  vi.stubGlobal('sleep', async () => { pauses++; });
  vi.stubGlobal('mcp', async () => ({host_status:[{host_id:'a',ok:false,state:'partial'},{host_id:'b',ok:searches++ > 0,state:'x'}]}));
  vi.stubGlobal('herder', async (name: string, args: any) => {
    if (name === 'goal_list') return {tasks:notes};
    if (name === 'goal_set') items.push(args);
    if (name === 'mailbox_post') letters.push(args.text);
    if (name === 'workflow_list') return {workflows:[]};
    if (name === 'workflow_runs') return {runs:args.name ? [{state:'completed',updated_at_ms:time,result:{check:{kind:'ok'}}}] : []};
    return {};
  });
  expect((await main()).faults).toEqual({});
  expect(items).toEqual([]);
  expect([looks,searches,pauses]).toEqual([2,2,2]);
  expect(letters[0].match(/GrepMesh out of time/g)).toHaveLength(1);
  expect(letters[0]).toMatch(/w19 \(waits\); 10 more$/m);
});
test('daily letter calls out the dear-button-pressing job, not ordinary or tiny jobs', () => {
  const settings = { manyCalls: 30, smallOutputMedian: 300, dearShare: 0.5, outlierMultiplier: 5, planWeekShare: 1, maxJobs: 3 };
  const jobs = [
    { id:'opus-presses-minimax-buttons', yesterdayUsd:12, weekUsd:12, medianJobUsd7d:4, planWeekPercent:2,
      models:{'anthropic/opus':{calls:40,medianOutputTokens:200,apiUsd:8},'minimax/m1':{calls:60,medianOutputTokens:500,apiUsd:4}} },
    { id:'dear-normal', yesterdayUsd:2, weekUsd:3, medianJobUsd7d:4, planWeekPercent:0.2,
      models:{'anthropic/opus':{calls:35,medianOutputTokens:800,apiUsd:2}} },
    ...Array.from({length:10},(_,i)=>({id:`small-${i}`,yesterdayUsd:0.01,weekUsd:0.01,medianJobUsd7d:4,planWeekPercent:0.01,models:{'minimax/m1':{calls:2,medianOutputTokens:90,apiUsd:0.01}}})),
  ];
  expect(jobCostLines(jobs,settings)).toEqual([
    expect.stringContaining('opus-presses-minimax-buttons'),
  ]);
  expect(jobCostLines(jobs,settings)[0]).toContain('let the cheap model press the buttons itself');
  expect(jobCostLines([{id:'ordinary',yesterdayUsd:1,weekUsd:1,medianJobUsd7d:1,planWeekPercent:0.1,models:{'minimax/m1':{calls:2,medianOutputTokens:90,apiUsd:1}}}],settings)).toEqual([]);
});
