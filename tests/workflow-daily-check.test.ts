import { execFileSync } from 'node:child_process';
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import main, { continuation, iso, jobCostLines, on, reason, superseded } from '../crates/herder/workflows/daily-check.js';

// Model only the healthy decision for tests unrelated to discovery. The Rust
// planner is tested independently and used by the engine's daily-check tests.
beforeEach(() => vi.stubGlobal('decide', async (_name:string, {fleet,servers}:any) => ({
  peers:fleet.host_status.map((h:any)=>h.host_id).filter((id:string)=>!servers.includes(id)),
  offline:[], failures:[], unaccounted:false,
})));
afterEach(() => vi.unstubAllGlobals());
test('one item per open fault, independent probes and a letter even on recovery', async () => {
  expect(on.cron).toBe('0 6 * * *');
  let time = 1800000000000, broken = true;
  const tasks: any[] = [], letters: any[] = [], saved = new Map();
  vi.stubGlobal('now', async () => time);
  vi.stubGlobal('state', { get: (k: string) => saved.get(k), set: (k: string,v: any) => saved.set(k,v) });
  vi.stubGlobal('exec', async ({argv}: any) => ({exitCode:0, stdout:argv[0] === 'ps' ? '2 1024 3600' : argv.length === 7 ? argv[5].includes('mail-border') ? '{"count":0,"members":[]}' : '{"failed":{},"unconfirmed":0}' : '100'}));
  vi.stubGlobal('sleep', async () => null);
  const allHosts = ['server-100','server-44','server-88','local'];
  const mesh = vi.fn(async (_:string,tool:string,args:any) => ({state:'done',host_status:
    (tool==='list_locations'?allHosts:args.hosts).map((host_id:string)=>({host_id,ok:true,state:'ok'}))}));
  vi.stubGlobal('mcp', mesh);
  vi.stubGlobal('herder', async (name: string, args: any) => {
    if (name === 'session_list' && broken) throw Error('timeout');
    if (name === 'goal_list') return {tasks};
    if (name === 'goal_set') tasks.push({...args,from:args.me,at:new Date(time).toISOString()});
    if (name === 'mailbox_post') letters.push(args);
    if (name === 'workflow_list') return {workflows:[]};
    if (name === 'discover_instances') return {instances:[{instance_ref:'opencode-noticeplace-local'}]};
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
  expect(mesh).toHaveBeenCalledTimes(9);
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
  const time = 1800000000000, letters: any[] = [], items: any[] = [], notes = Array.from({length:30}, (_,n) => ({id:`w${n}`,state:'blocked',standing:'waits',note:'Waiting for release',at:'2020'}));
  let looks = 0, pauses = 0, searches = 0;
  vi.stubGlobal('now', async () => time);
  vi.stubGlobal('state', { get: () => ({tools:88}), set: () => 0 });
  vi.stubGlobal('exec', async ({argv}: any) => ({exitCode:0, stdout:argv[0] === 'ps' ? '2 1024 3600' : argv.length === 7 ? '{"failed":{},"unconfirmed":0}' : looks++ ? '88' : '40'}));
  vi.stubGlobal('sleep', async () => { pauses++; });
  vi.stubGlobal('mcp', async (_:string,tool:string,args:any) => {
    const servers = ['server-100','server-44','server-88'];
    const status = (ids:string[])=>ids.map(host_id=>({host_id,ok:true,state:'ok'}));
    if (tool==='list_locations') return {host_status:status([...servers,'a','b'])};
    if (args.query==='localhost') return {host_status:status(servers)};
    return {host_status:searches++===0 ? [{host_id:'a',ok:false,state:'partial'},{host_id:'b',ok:false,state:'error'}] : status(['a','b'])};
  });
  vi.stubGlobal('herder', async (name: string, args: any) => {
    if (name === 'goal_list') return {tasks:notes};
    if (name === 'goal_set') items.push(args);
    if (name === 'mailbox_post') letters.push(args.text);
    if (name === 'workflow_list') return {workflows:[]};
    if (name === 'discover_instances') return {instances:[{instance_ref:'opencode-noticeplace-local'}]};
    if (name === 'workflow_runs') return {runs:args.name ? [{state:'completed',updated_at_ms:time,result:{check:{kind:'ok'}}}] : []};
    return {};
  });
  expect((await main()).faults).toEqual({});
  expect(items).toEqual([]);
  expect([looks,searches,pauses]).toEqual([2,2,2]);
  expect(letters[0]).not.toContain('GrepMesh out of time');
  expect(letters[0]).toMatch(/w19 \(Waiting for release\); 10 more$/m);
});

test('documented dependency waits are listed but real blockers and overdue waits remain stale', async () => {
  const at = 1800000000000, old = iso(at-86400000);
  const items = [
    {id:'release',state:'blocked',standing:'waits',note:'Waiting for OpenCode release',at:old},
    {id:'fault',state:'blocked',standing:'waits',note:'API returns 503',at:old},
    {id:'owner',state:'blocked',standing:'waits',needsOwner:true,note:'Waiting for approval',at:old},
    {id:'overdue',state:'blocked',standing:'waits',due:iso(at-1000),note:'Waiting for release',at:old},
    {id:'unknown',state:'blocked',note:'Waiting for release',at:old},
    {id:'reopened',state:'open',standing:'free',note:'Waiting for release',at:old},
  ];
  const {report,letters} = await regressionMorning({at,items});
  expect(report.faults.stale).toBe('5 unchanged for 24h: fault, owner, overdue, unknown, reopened');
  expect(letters[0]).toContain('waiting: release (Waiting for OpenCode release)');
});

test('only a completed self-check STARTED after failure clears its active alert', async () => {
  const at = 1800000000000, fail = {id:'fail',state:'failed',created_at_ms:at-10000,updated_at_ms:at-5000,metadata:{workflow_name:'daily-check'}};
  for (const [run,clear] of [
    [{id:'running',state:'running',created_at_ms:at-1000},false],
    [{id:'old',state:'completed',created_at_ms:at-6000},false],
    [{id:'equal',state:'completed',created_at_ms:at-5000},false],
    [{id:'new',state:'completed',created_at_ms:at-1000},true],
  ] as const) {
    const {report} = await regressionMorning({at,failed:[fail],recovery:[run]});
    expect(report.metrics.failed).toBe(1);
    expect(Boolean(report.faults['failed-daily-check'])).toBe(!clear);
  }
  const {report} = await regressionMorning({at,failed:[fail],recovery:[]});
  expect(report.faults['failed-daily-check']).toContain('run fail');
});

test('the nightly pass counts wherever its instance ran it, home trials of 27.12 do not hide it', async () => {
  const at = Date.parse('2026-12-29T06:00:00Z');
  // Real listings of 29.12: the cron pass ran on codex-local at 04:20 MSK; home has only the manual trials of 27.12.
  const asked: string[] = [];
  const {report} = await regressionMorning({
    at,
    instances:[{instance_ref:'opencode-noticeplace-local'},{instance_ref:'codex-local'}],
    nightlyRuns:(args:any)=>{
      asked.push(args.instance_ref);
      return args.instance_ref === 'codex-local'
        ? [{id:'job-045af414532885ab5a2953c6edc73142caa1c432fcb8298f1db88d5721039849',state:'completed',updated_at_ms:1798507253028,result:{check:{kind:'ok'}}}]
        : [{id:'job-41694cec677be5',state:'completed',updated_at_ms:1798392787748,result:{check:{kind:'ok'}}},
           {id:'job-bcfff566beee75',state:'failed',updated_at_ms:1798387171989,result:{check:{step:'chat',code:'too long'}}}];
    },
  });
  expect(asked).toEqual(expect.arrayContaining(['opencode-noticeplace-local','codex-local']));
  expect(report.metrics.nightlyOK).toBe(1);
  expect(report.faults.nightly).toBeUndefined();
});

test('NUL padding is not a failure; malformed content is visible without losing valid wakes', async () => {
  const at = 1800000000000;
  const wake = {type:'wake',atMs:at,from:'test',upTo:1};
  const rows = [JSON.stringify({...wake,failed:'transient'}),'\0'.repeat(890),JSON.stringify(wake),
    JSON.stringify({...wake,from:'still-failed',failed:'no_route'}),JSON.stringify({...wake,from:'unconfirmed',unconfirmed:true})];
  const clean = await regressionMorning({at,lines:rows});
  expect(clean.report.metrics).toMatchObject({undelivered:1,unconfirmed:1});
  expect(clean.report.faults.undeliveredJournal).toBeUndefined();
  const corrupt = await regressionMorning({at,lines:[...rows,'{broken']});
  expect(corrupt.report.metrics).toMatchObject({undelivered:1,unconfirmed:1,journalMalformed:1});
  expect(corrupt.report.faults.undeliveredJournal).toContain('1 malformed');
});

test('scope Linux, preserve all peers, poll original pending job, and flag partial or missing hosts', async () => {
  const servers = ['server-100','server-44','server-88'], peers = ['archive','mac-mini'];
  const status = (ids:string[]) => ids.map(host_id=>({host_id,ok:true,state:'ok'}));
  const healthy = await regressionMorning({mesh:(tool,args)=>{
    if (tool==='list_locations') return {host_status:status([...servers,...peers])};
    if (tool==='search_status') return {state:'done',host_status:status(peers)};
    if (args.query==='localhost') return {state:'done',host_status:status(servers)};
    return {state:'running',job_id:'original'};
  }});
  expect(healthy.report.faults).toEqual({});
  expect(healthy.report.metrics).toMatchObject({hosts:5,meshFailures:0,meshPartial:0});
  expect(healthy.calls).toContainEqual(['search',{hosts:servers,roots:['/etc'],path_globs:['**/hosts'],query:'localhost',mode:'literal',max_matches:3,wait_ms:3000}]);
  expect(healthy.calls).toContainEqual(['search_status',{job_id:'original'}]);
  const bad = await regressionMorning({mesh:(tool,args)=>{
    if (tool==='list_locations') return {host_status:status([...servers,...peers])};
    if (args.query==='localhost') return {state:'done',partial:true,host_status:[...status(servers.slice(0,2)),{host_id:'server-88',ok:false,state:'partial',error:'index timeout'}]};
    return {state:'done',host_status:status(['archive'])};
  }});
  expect(bad.report.metrics).toMatchObject({hosts:5,meshFailures:2,meshPartial:1});
  expect(bad.report.faults.meshFailures).toContain('server-88 (index timeout)');
  expect(bad.report.faults.meshFailures).toContain('mac-mini (missing host status)');
});

test('job cost pure choice uses the real report shape and leaves ordinary and tiny jobs out', () => {
  const settings = {manyCalls:30,smallOutputMedian:300,dearShare:.5,outlierMultiplier:5,planWeekShare:1,maxJobs:3};
  const jobs = [
    {root:'owner-case',title:'owner-case',calls:100,apiUsd:12,weekPercent:{plan:2},models:{opus:{calls:40,apiUsd:8,medianOutputTokens:120},minimax:{calls:60,apiUsd:4}},branches:[],missing:[]},
    {root:'dear-normal',title:'dear-normal',calls:35,apiUsd:2,weekPercent:{plan:.2},models:{opus:{calls:35,apiUsd:2}},branches:[],missing:[]},
    ...Array.from({length:10},(_,i)=>({root:`small-${i}`,title:`small-${i}`,calls:2,apiUsd:.01,weekPercent:{plan:.01},models:{minimax:{calls:2,apiUsd:.01}},branches:[],missing:[]})),
  ];
  const lines = jobCostLines(jobs,settings);
  expect(lines).toHaveLength(1);
  expect(lines[0]).toContain('owner-case');
  expect(lines[0]).toContain('120');
  expect(lines[0]).toContain('let the cheap model press the buttons itself');
  expect(jobCostLines([jobs[1]],settings)).toEqual([]);
});

test('daily letter includes the standout job-cost line and omits ordinary jobs', async () => {
  const settings = {manyCalls:30,smallOutputMedian:300,dearShare:.5,outlierMultiplier:5,planWeekShare:1,maxJobs:3};
  const jobs = [
    {title:'owner case',apiUsd:12,models:{opus:{calls:40,apiUsd:8,medianOutputTokens:120},minimax:{calls:60,apiUsd:4}},weekPercent:{plan:.2}},
    {title:'dear normal',apiUsd:2,models:{opus:{calls:35,apiUsd:2}},weekPercent:{plan:.2}},
    ...Array.from({length:10},(_,i)=>({title:`small ${i}`,apiUsd:.01,models:{minimax:{calls:2,apiUsd:.01}},weekPercent:{plan:.01}})),
  ];
  const {letters} = await regressionMorning({costJobs:jobs,costSettings:settings});
  expect(letters[0]).toContain('owner case');
  expect(letters[0]).toContain('let the cheap model press the buttons itself');
  expect(letters[0]).not.toContain('small 0');
  expect(letters[0]).not.toContain('dear normal');
  const ordinary = await regressionMorning({costJobs:jobs.slice(1)});
  expect(ordinary.letters[0]).not.toMatch(/likely remedy|usage not visible/);
});

test.each([[30,299,8,true],[29,299,8,false],[30,300,8,false],[30,100,5,false]])('short calls: %i, median %i, cost %i', (calls,medianOutputTokens,apiUsd,expected)=>{
  const job = {title:'buttons',apiUsd:10,models:{opus:{calls,medianOutputTokens,apiUsd},minimax:{calls:60,apiUsd:10-apiUsd}}};
  expect(jobCostLines([job]).length).toBe(expected?1:0);
});

test.each([[5,2,false],[6,1,false],[6,1.1,true]])('weekly comparison: $%i, plan %f', (apiUsd,share,expected)=>{
  const job = {title:'large',apiUsd,models:{cheap:{calls:40,apiUsd:1,medianOutputTokens:20},opus:{calls:1,apiUsd:apiUsd-1}},weekPercent:{first:share,second:.8}};
  const lines = jobCostLines([job],undefined,[1,1,10]);
  expect(lines.length).toBe(expected?1:0);
  expect(lines.join()).not.toContain('press the buttons');
});

test.each([[4000,true],[60000,false]] as const)('Claude total output %i', (total,expected)=>{
  const job = {title:'Claude',apiUsd:10,models:{opus:{calls:40,medianOutputTokens:null,averageOutputTokens:total/40,apiUsd:8},mini:{calls:60,apiUsd:2}}};
  const lines = jobCostLines([job]);
  expect(lines.length).toBe(expected?1:0);
  if (expected) expect(lines[0]).toContain('average 100');
});

test.each([2,20])('read partial cost pages before judging (%i)',async pending=>{
  const page = vi.fn(()=>({weekCosts:[1],yesterday:[],...(pending-- > 0 ? pending%2 ? {issues:['partial: more records pending']} : {jobs:[{missing:['Claude: новые события прочитаны не полностью']}]} : {})}));
  const stuck = pending===20;
  const {letters} = await regressionMorning({page});
  expect(page).toHaveBeenCalledTimes(stuck?20:3);
  expect(letters[0].includes('still partial')).toBe(stuck);
});

test('a letter held for a member herder knows no account or model of is counted and filed', async () => {
  const {report} = await regressionMorning({border:2});
  expect(report.metrics.mailBorder).toBe(2);
  expect(report.faults.mailBorder).toBe('mailBorder: 2 letters to a member whose account or model herder does not know: stranger (2)');
  expect((await regressionMorning({border:0})).report.faults.mailBorder).toBeUndefined();
});

// Calls the real workflow entry point; all I/O, sleeps and writes are synthetic.
async function regressionMorning({at=1800000000000,items=[],failed=[],recovery=[],lines,costJobs,costSettings,mesh,page,instances,nightlyRuns,border=0}: {
  page?:()=>any,
  at?:number,items?:any[],failed?:any[],recovery?:any[],lines?:string[],costJobs?:any[],costSettings?:any,mesh?:(tool:string,args:any)=>any,
  instances?:any[],nightlyRuns?:(args:any)=>any, border?:number
} = {}) {
  const letters:string[] = [], calls:any[] = [];
  vi.stubGlobal('now',async()=>at);
  vi.stubGlobal('state',{get:(key:string)=>key==='jobCostSettings'?costSettings:null,set:()=>null});
  vi.stubGlobal('sleep',async()=>null);
  vi.stubGlobal('exec',async ({argv}:any)=>{
    if (argv[0]==='ps') return {exitCode:0,stdout:'2 1024 3600'};
    if (argv.length===7 && argv[5].includes('mail-border')) return {exitCode:0,stdout:JSON.stringify({count:border,members:border?[['stranger',border]]:[]})};
    if (argv.length!==7) return {exitCode:0,stdout:'100'};
    if (!lines) return {exitCode:0,stdout:'{"failed":{},"unconfirmed":0,"malformed":0}'};
    const script = argv[5].replace("root.glob('*.jsonl')",'[root]').replace("path.open(errors='replace')",'sys.stdin').replace('assert root.is_dir()','');
    return {exitCode:0,stdout:execFileSync('python3',['-c',script,argv[6]],{input:lines.join('\n'),encoding:'utf8'})};
  });
  vi.stubGlobal('herder',async (name:string,args:any)=>{
    if (name==='session_list' && args?.cost_days===7 && page) return {jobCosts:page()};
    if (name==='session_list') return {jobCosts:{jobs:[],yesterday:costJobs??[],weekCosts:(costJobs??[]).map(j=>j.apiUsd)}};
    if (name==='goal_list') return {tasks:items};
    if (name==='workflow_list') return {workflows:[{name:'daily-check'}]};
    if (name==='discover_instances') return {instances:instances ?? [{instance_ref:'opencode-noticeplace-local'}]};
    if (name==='workflow_runs') {
      if (args.name==='nightly-live-path') return {runs:nightlyRuns ? nightlyRuns(args) : [{state:'completed',updated_at_ms:at,result:{check:{kind:'ok'}}}]};
      if (args.name==='daily-check') return {runs:args.state==='completed'?recovery.filter(r=>r.state==='completed'):recovery};
      return {runs:args.state==='failed'?failed:[]};
    }
    if (name==='mailbox_post') letters.push(args.text);
    return {};
  });
  vi.stubGlobal('mcp',async (_target:string,tool:string,args:any)=>{
    calls.push([tool,args]);
    if (mesh) return mesh(tool,args);
    const hosts = Array.isArray(args.hosts)?args.hosts:['server-100','server-44','server-88','archive'];
    return {state:'done',host_status:hosts.map((host_id:string)=>({host_id,ok:true,state:'ok'}))};
  });
  return {report:await main(),letters,calls};
}

test('an accounted partial discovery searches the reachable peers and names the powered-off Mac in the report', async () => {
  const linux = ['server-100','server-44','server-88'], peers = ['archive','mac-mini','yadisk'];
  const offline = {id:'mac-intel-node',reason:'connect; io_kind=ConnectionRefused; errno=111'};
  const status = (ids:string[])=>ids.map(host_id=>({host_id,ok:true,state:'ok'}));
  const fleet = {partial:true,host_status:[
    ...status([...linux,...peers]), {host_id:offline.id,ok:false,state:'failed',error:offline.reason},
  ]};
  const decide = vi.fn(async () => ({peers,offline:[offline],failures:[],unaccounted:false}));
  vi.stubGlobal('decide',decide);
  const {report,letters,calls} = await regressionMorning({mesh:(tool,args)=>{
    if (tool==='list_locations') return fleet;
    return {state:'complete',host_status:status(args.hosts)};
  }});
  expect(decide).toHaveBeenCalledWith('grepmesh_discovery_v1',{fleet,servers:linux,expectedOffline:offline.id});
  expect(report.metrics).toMatchObject({hosts:7,meshFailures:0,meshPartial:0});
  expect(report.faults).toEqual({});
  expect(letters[0]).toContain(`GrepMesh: ${offline.id} intentionally offline (${offline.reason})`);
  expect(letters[0]).toContain('faults: none');
  expect(calls.filter(([tool])=>tool==='search')).toEqual([
    ['search',{hosts:linux,roots:['/etc'],path_globs:['**/hosts'],query:'localhost',mode:'literal',max_matches:3,wait_ms:3000}],
    ['search',{hosts:peers,query:'nightly-live-path.ts',mode:'literal',max_matches:3,wait_ms:3000}],
  ]);
});

test.each(['missing host status','search exception'])('discovery and search diagnostics survive: %s', async why => {
  const peer = 'unplanned-peer';
  const failure = {id:peer,reason:'peer unavailable',partial:false};
  vi.stubGlobal('decide',async () => ({peers:[peer],offline:[],failures:[failure],unaccounted:false}));
  const {report} = await regressionMorning({mesh:(tool,args)=>{
    if (tool==='list_locations') return {partial:true,host_status:[{host_id:peer,ok:false,state:'failed',error:failure.reason}]};
    if (args.query==='localhost') return {state:'complete',host_status:args.hosts.map((host_id:string)=>({host_id,ok:true,state:'ok'}))};
    if (why==='search exception') throw Error(why);
    return {state:'complete',host_status:[]};
  }});
  expect(report.faults.grepmesh).toBeUndefined();
  expect(report.faults.meshFailures).toBe(`meshFailures: ${peer} (${failure.reason}; ${why})`);
});

test('partial discovery with no accountable failed row is still a fault', async () => {
  vi.stubGlobal('decide',async () => ({peers:['archive'],offline:[],failures:[],unaccounted:true}));
  const {report,calls} = await regressionMorning();
  expect(report.faults.grepmesh).toContain('unaccounted partial discovery');
  expect(report.metrics).toMatchObject({hosts:4,meshFailures:0});
  expect(calls.filter(([tool])=>tool==='search')).toHaveLength(4);
});
