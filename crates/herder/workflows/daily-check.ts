// Save as daily-check on opencode-noticeplace-local. UTC cron: 09:00 Moscow.
// Requires trusted exec for ps and Python 3.11 in ~/.local/bin (local MCP client and delivery journal).
export const on = { cron: '0 6 * * *' };
const day = 86400000;
const topic = 'agent-herder', me = 'daily-check';
const owner = 'opencode-noticeplace-local';
// The sandbox has no Date: UTC time of an epoch ms, as the items carry it (civil-from-days).
export function iso(ms: number) {
  const days = Math.floor(ms / day), z = days + 719468, era = Math.floor(z / 146097), doe = z - era * 146097;
  const yoe = Math.floor((doe - Math.floor(doe / 1460) + Math.floor(doe / 36524) - Math.floor(doe / 146096)) / 365);
  const doy = doe - (365 * yoe + Math.floor(yoe / 4) - Math.floor(yoe / 100)), mp = Math.floor((5 * doy + 2) / 153);
  const month = mp < 10 ? mp + 3 : mp - 9, year = yoe + era * 400 + (month <= 2 ? 1 : 0), rest = ms - days * day;
  const pad = (n: number, size = 2) => String(Math.floor(n)).padStart(size, '0');
  return `${pad(year, 4)}-${pad(month)}-${pad(doy - Math.floor((153 * mp + 2) / 5) + 1)}`
    + `T${pad(rest / 3600000)}:${pad(rest / 60000 % 60)}:${pad(rest / 1000 % 60)}.${pad(rest % 1000, 3)}Z`;
}
const moscowDay = (ms: number) => iso(ms + 10800000).slice(0,10);
const parsed = (v: any) => typeof v === 'string' ? JSON.parse(v) : v;

// Keep credentials and letter contents outside the workflow journal. Only counts leave the process.
const tools = `import pathlib,json,tomllib,urllib.request as u
c=tomllib.loads((pathlib.Path.home()/'.codex/config.toml').read_text())['mcp_servers']['agent-herder']
r=u.urlopen(u.Request(c['url'],json.dumps(dict(jsonrpc='2.0',id=1,method='tools/list',params={})).encode(),{**c['http_headers'],'Content-Type':'application/json','Accept':'application/json, text/event-stream'}),timeout=8)
print(len(json.load(r)['result']['tools']))`;
// A line that a power cut left unreadable is skipped, as herder itself does.
const letters = `import pathlib,json,sys
from collections import Counter
root=pathlib.Path.home()/'.local/state/agent-herder/channels/topics'
assert root.is_dir()
last={}
for path in root.glob('*.jsonl'):
    for line in path.open(errors='replace'):
        try: row=json.loads(line)
        except ValueError: continue
        if row.get('type')!='wake' or row['atMs']<int(sys.argv[1]): continue
        last[(path,row['from'],row['upTo'])]=row
print(json.dumps(dict(failed=Counter(str(r['failed']) for r in last.values() if r.get('failed')),unconfirmed=sum(1 for r in last.values() if r.get('unconfirmed') and not r.get('failed')))))`;

// exec sees only the system PATH, without the user's own Python.
const python = (...args: string[]) => local(['bash','-c','exec ~/.local/bin/python3.11 "$@"','python3.11','-c',...args]);

// The default time limit: it runs from the admission, and a busy engine needs half a minute to start a process.
async function local(argv: string[]) {
  const r = await exec({argv});
  if (r.exitCode !== 0 || !r.stdout.trim() || r.truncated)
    throw Error(`exit ${r.exitCode}, timed out ${r.timedOut}: ${r.stderr?.trim().split('\n').pop() || 'no output'}`);
  return r.stdout.trim();
}

// What a worker needs from an error, without keys and capability links.
export const reason = (e: any) => String(e?.message ?? e)
  .replace(/https?:\/\/\S+/g,'<url>').replace(/(bearer\s+|gptk_|(?:token|key|password|secret)[\w-]*[\\"']*\s*[=:]\s*[\\"']*)[^\s\\"']+/gi,'$1<cut>').slice(0,300);

// The probes run in the background of their server: `working` carries the id under which the answer waits.
export const continuation = (r: any): string | undefined =>
  r?.status === 'working' ? /bezhands_continue\W+id\W+([\w-]+)/.exec(JSON.stringify(r.next_call))?.[1] : undefined;

// A newer run took the place of a failed one, or the one-off workflow is gone. Autopilot runs have no saved workflow.
export const superseded = (run: any, name: string, others: any[], saved: Set<string>) => run.state === 'failed'
  && (others.some(r => r.created_at_ms > run.created_at_ms) || (!saved.has(name) && !name.startsWith('autopilot')));

export function jobCostLines(jobs: any[], settings: any): string[] {
  if (!Array.isArray(jobs) || !settings || !Object.values(settings).every(Number.isFinite)) return [];
  if (jobs.length && jobs.some(j => !Number.isFinite(j.yesterdayUsd) || !Number.isFinite(j.weekUsd)))
    return jobs.slice(0,settings.maxJobs).map(j => `${j.id ?? j.root ?? j.title ?? 'unnamed job'}: yesterday's usage not visible; cannot assess daily outliers.`);
  const median = (values: number[]) => {
    const sorted = values.filter(Number.isFinite).sort((a,b) => a-b);
    return sorted.length ? (sorted[Math.floor((sorted.length-1)/2)] + sorted[Math.ceil((sorted.length-1)/2)]) / 2 : NaN;
  };
  const baseline = median(jobs.map(j => j.medianJobUsd7d));
  return jobs.filter(j => Number.isFinite(j.yesterdayUsd) && Number.isFinite(j.weekUsd)).filter(j => {
    const models = Object.values(j.models ?? {}) as any[];
    const costlySmallCalls = models.some(m => m.calls >= settings.manyCalls
      && Number.isFinite(m.medianOutputTokens) && m.medianOutputTokens < settings.smallOutputMedian
      && m.apiUsd > j.yesterdayUsd * settings.dearShare
      && models.some(other => other !== m && other.calls > 0 && m.apiUsd / m.calls > other.apiUsd / other.calls));
    return costlySmallCalls || (baseline > 0 && j.yesterdayUsd > baseline * settings.outlierMultiplier
      && j.planWeekPercent > settings.planWeekShare);
  }).sort((a,b) => b.yesterdayUsd-a.yesterdayUsd).slice(0,settings.maxJobs).map(j => {
    const models = Object.entries(j.models ?? {}).map(([name,m]:any) => `${name} ${m.calls} calls, median output ${Number.isFinite(m.medianOutputTokens) ? `${m.medianOutputTokens} tokens` : 'usage not visible'}, $${Number(m.apiUsd ?? 0).toFixed(2)}`).join('; ');
    const remedy = Object.values(j.models ?? {}).some((m:any) => m.calls >= settings.manyCalls && Number.isFinite(m.medianOutputTokens) && m.medianOutputTokens < settings.smallOutputMedian)
      ? 'let the cheap model press the buttons itself' : 'review the job scope and plan usage';
    return `${j.id ?? j.title ?? 'unnamed job'}: $${Number(j.yesterdayUsd).toFixed(2)} yesterday; ${models || 'model usage not visible'}; likely remedy: ${remedy}`;
  });
}

export default async function main() {
  const time = Number(await now()), since = time - day;
  const date = moscowDay(time);
  const yesterday = moscowDay(since);
  const metrics: Record<string, number> = {}, faults: Record<string,string> = {};
  const notes: string[] = [];
  // Twice, because a restart or a short pause of a server is no fault. Only the last look counts.
  type Look = (faults: Record<string,string>, notes: string[]) => Promise<void>;
  const probe = async (key: string, call: string, run: Look) => {
    const look = async () => {
      const found: Record<string,string> = {}, told: string[] = [];
      try { await run(found,told); }
      catch (e) { found[key] = `${key}: ${call} failed twice, last at ${iso(Number(await now()))}: ${reason(e)}`; }
      return {found,told};
    };
    let last = await look();
    if (Object.keys(last.found).length) { await sleep(30000); last = await look(); }
    Object.assign(faults,last.found);
    notes.push(...last.told);
  };
  let previous: any, tasks: any[] | undefined, waiting: any[] = [];
  let costLines: string[] = [];
  await probe('baseline', 'state.get', async () => { previous = await state.get(yesterday); });
  await probe('tools', 'tools/list over the MCP address of ~/.codex/config.toml', async (faults) => {
    const n = metrics.tools = Number(await python(tools));
    if (!n || n < previous?.tools) faults.tools = `tools: ${n}, yesterday ${previous?.tools ?? 'unknown'}`;
  });
  for (const [name,args] of Object.entries({session_list:{cost_days:7}, mailbox_list:{me}, goal_list:{topic}, search_sessions:{query:me}})) {
    await probe(name, `herder ${name} ${JSON.stringify(args)}`, async (faults, told) => {
      const start = Number(await now());
      const result = parsed(await herder(name,args));
      const ms = metrics[name+'Ms'] = Number(await now()) - start;
      if (ms > 5000) faults[name] = `${name}: ${ms} ms (>5000)`;
      if (name === 'session_list') {
        const settings = await state.get('jobCostSettings');
        const jobs = result.jobCosts?.jobs ?? result.job_costs?.jobs;
        if (!Array.isArray(jobs) || !settings) told.push('Job cost usage not visible; no outliers assessed.');
        else costLines = jobCostLines(jobs,settings);
      }
      if (name === 'goal_list') {
        tasks = result.tasks.filter((t:any) => !['done','cancelled'].includes(t.state));
        const old = tasks!.filter(t => t.at <= iso(since));
        waiting = old.filter(t => t.state === 'blocked' && t.note?.trim());
        const stale = old.filter(t => !waiting.includes(t));
        metrics.stale = stale.length;
        const unattended = stale.filter(t => t.from !== me);
        if (unattended.length) faults.stale = `${unattended.length} unchanged for 24h: ${unattended.slice(0,5).map(t=>t.id).join(', ')}`;
      }
    });
  }
  await probe('process', 'ps -C herder-http', async () => {
    const values = (await local(['ps','-C','herder-http','-o','pcpu=,rss=,etimes=','--sort=-etimes'])).split('\n')[0].split(/\s+/).map(Number);
    if (values.length !== 3 || !values.every(Number.isFinite)) throw Error('invalid ps');
    [metrics.cpuPercent, metrics.rssKiB, metrics.uptimeSec] = values;
  });
  const runs = async (args: any) => parsed(await herder('workflow_runs',{instance_ref:owner,...args})).runs;
  await probe('runs', 'herder workflow_runs', async (faults) => {
    // The engine caps each list at 500; frequent successful runs would hide failures.
    const recent = [];
    for (const state of ['failed','running','queued']) {
      for (const r of await runs({state,limit:500})) if (r.updated_at_ms >= since) recent.push(r);
    }
    const failed = recent.filter((r:any) => r.state === 'failed');
    const stuck = recent.filter((r:any) => ['running','queued'].includes(r.state) && r.updated_at_ms <= time-3600000);
    metrics.failed = failed.length;
    metrics.stuck = stuck.length;
    const saved = new Set<string>(parsed(await herder('workflow_list',{instance_ref:owner})).workflows.map((w:any) => w.name));
    for (const r of [...failed,...stuck]) {
      const name = r.metadata.workflow_name ?? r.metadata.workflow;
      if (name === 'nightly-live-path') continue;
      if (superseded(r,name,await runs({name,limit:20}),saved)) continue;
      const kind = r.state === 'failed' ? 'failed' : 'stuck';
      faults[`${kind}-${name}`] = `${name}: ${kind}, run ${r.id}, inactive ${Math.floor((time-r.updated_at_ms)/60000)} min`;
    }
  });
  // Consume the saved nightly verdict; never start a chat or repeat its steps.
  await probe('nightly', 'herder workflow_runs nightly-live-path', async (faults) => {
    const [last] = await runs({name:'nightly-live-path',limit:1});
    const check = last?.result?.check;
    metrics.nightlyOK = Number(last?.updated_at_ms >= since && check?.kind === 'ok');
    if (!metrics.nightlyOK) faults.nightly = `nightly-live-path: 0 fresh passes; ${check?.step ?? last?.state ?? 'missing'} ${check?.code ?? ''}`;
  });
  // Some sessions can never be woken from here, so only more of them than yesterday is a fault.
  await probe('undelivered', 'the wake lines of the mailbox files', async (faults) => {
    const {failed,unconfirmed} = JSON.parse(await python(letters,String(since)));
    const n = metrics.undelivered = Object.values<number>(failed).reduce((a,b) => a + b, 0);
    metrics.unconfirmed = unconfirmed;
    if (n > previous?.undelivered) faults.undelivered = `undelivered: ${n}, yesterday ${previous.undelivered}: ${reason(JSON.stringify(failed))}`;
  });
  await probe('grepmesh', 'grepmesh search "nightly-live-path.ts" on all hosts', async (faults,notes) => {
    const call = async (tool:string,args:any) => {
      let r = parsed(await mcp('mcp:shell:server-100:grepmesh',tool,args));
      for (let i = 0, id = continuation(r); id && i < 6; i++, id = continuation(r))
        r = parsed(await mcp('mcp:shell:server-100:grepmesh',tool,{bezhands_continue:{id}}));
      return r;
    };
    let r = await call('search',{query:'nightly-live-path.ts',hosts:'*',mode:'literal',max_matches:3,wait_ms:3000});
    if (r.state === 'running') r = await call('search_status',{job_id:r.job_id});
    const hosts: any[] = r.host_status ?? [];
    if (!hosts.length || r.state === 'running' || r.error) throw Error(`no full answer: ${JSON.stringify(r.error ?? r.message ?? r.state ?? r.status)}`);
    metrics.hosts = hosts.length;
    const told = (rows: any[]) => rows.map(h => `${h.host_id} (${reason(h.error ?? h.state)})`).join(', ');
    // A partial host answered, but ran out of its time for so wide a search: told in the letter, no repair item.
    const partial = hosts.filter(h => h.state === 'partial'), bad = hosts.filter(h => !h.ok && !partial.includes(h));
    metrics.meshPartial = partial.length;
    if (partial.length) notes.push(`GrepMesh out of time on ${told(partial)}`);
    metrics.meshFailures = bad.length;
    if (bad.length) faults.meshFailures = `meshFailures: ${told(bad)}`;
  });
  const fresh = metrics.uptimeSec < 900 ? ['cpuPercent','rssKiB'] : [];
  const lines = Object.entries(metrics).map(([key,n]) => `${key}: ${n} (${fresh.includes(key) ? 'just restarted' : `yesterday ${previous?.[key] ?? '—'}`})`);
  // The mailbox refuses a letter over 16 KiB.
  const told = waiting.slice(0,20).map(t => `${t.id} (${t.note.trim().slice(0,120)})`);
  if (waiting.length > told.length) told.push(`${waiting.length - told.length} more`);
  if (told.length) lines.push(`waiting: ${told.join('; ')}`);
  lines.push(...costLines);
  // If the list failed, defer writes until open items can be checked again.
  if (!tasks) notes.push('Open items unavailable; filing deferred.');
  else for (const [key,detail] of Object.entries(faults)) {
    const prefix = `${me}-${key}-`;
    if (tasks.some(t => t.id.startsWith(prefix) && /^\d{4}-\d{2}-\d{2}$/.test(t.id.slice(prefix.length)))) continue;
    try {
      await herder('goal_set',{topic,me,id:prefix+date,state:'open',size:'M',gain:'upkeep',
        text:`Repair ${detail} (${date}, ${owner}). Investigate the cause and fix it without repeating the nightly chat.`,
        check:`Verify ${key} on the affected path and show a daily-check report clear of this fault. Before: ${detail}.`});
    } catch { notes.push(`Could not file ${key}`); }
  }
  const text = [`Herder ${date} MSK`,...lines,`faults: ${Object.values(faults).join('; ') || 'none'}`,...notes].join('\n');
  // One letter a run: a second run of the same day has other figures.
  await herder('mailbox_post',{topic,me,to:['coordinator@agent-herder'],tag:'question',nonce:`${me}:${iso(time)}`,text});
  await state.set(date,metrics);
  return {date,metrics,faults,notes};
}
