import { afterEach, expect, test, vi } from 'vitest';
import main, { iso, on } from '../crates/herder/workflows/daily-check.js';

afterEach(() => vi.unstubAllGlobals());
test('one item per open fault, independent probes and a letter even on recovery', async () => {
  expect(on.cron).toBe('0 6 * * *');
  let time = 1800000000000, broken = true;
  const tasks: any[] = [], letters: any[] = [], saved = new Map();
  vi.stubGlobal('now', async () => time);
  vi.stubGlobal('state', { get: (k: string) => saved.get(k), set: (k: string,v: any) => saved.set(k,v) });
  vi.stubGlobal('exec', async ({argv}: any) => ({exitCode:0, stdout:argv[0] === 'ps' ? '2 1024 3600' : argv.length === 7 ? '0' : '100'}));
  const servers = ['server-100','server-44','server-88'];
  const others = ['archive','mac-mini'];
  const status = (ids:string[]) => ids.map(host_id=>({host_id,ok:true,state:'ok',error:null}));
  const mesh = vi.fn(async (_target:string, tool:string, args:any):Promise<any> => {
    if (tool === 'list_locations') return {host_status:status([...others,...servers])};
    if (tool === 'search_status') return {host_status:status(others)};
    return {host_status:status(args.hosts)};
  });
  vi.stubGlobal('mcp', mesh);
  vi.stubGlobal('sleep', async () => {});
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
  const pending = {state:'running', job_id:'job-search'};
  mesh.mockResolvedValueOnce({host_status:status([...others,...servers])})
    .mockResolvedValueOnce({host_status:status(servers)})
    .mockResolvedValueOnce({...pending,host_status:{local:{state:'running'}}})
    .mockResolvedValueOnce({...pending,host_status:{local:{state:'running'}}});
  time += 86400000;
  expect((await main()).metrics).toMatchObject({hosts:5,meshFailures:0});
  expect(tasks).toHaveLength(0);
  expect(mesh).toHaveBeenCalledWith(expect.anything(),'search',expect.objectContaining({hosts:servers,roots:['/etc'],path_globs:['**/hosts'],query:'localhost'}));
  expect(mesh).toHaveBeenCalledWith(expect.anything(),'search',expect.objectContaining({hosts:others,query:'nightly-live-path.ts'}));
  expect(mesh).toHaveBeenLastCalledWith('mcp:shell:server-100:grepmesh','search_status',{job_id:'job-search'});
  expect(letters).toHaveLength(3);
  expect(letters[2]).toMatchObject({tag:'question',to:['coordinator@agent-herder'],text:expect.stringContaining('faults: none')});
});

test('iso writes the same time as Date, leap days and year ends included', () => {
  for (const at of ['1970-01-01T00:00:00.000Z','2000-02-29T23:59:59.999Z','2026-12-31T21:00:00.007Z','2027-01-01T00:00:00.000Z','2028-02-29T06:05:04.030Z','2028-03-01T00:00:00.000Z','2100-02-28T12:00:00.000Z','2100-03-01T12:00:00.000Z'])
    expect(iso(Date.parse(at))).toBe(at);
});
