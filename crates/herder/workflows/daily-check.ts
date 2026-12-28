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
const letters = `import pathlib,json,sys
root=pathlib.Path.home()/'.local/state/agent-herder/channels/topics'
assert root.is_dir()
pending=set()
for path in root.glob('*.jsonl'):
    for line in path.open():
        if not line.strip(): continue
        row=json.loads(line)
        if row.get('type')!='wake' or row['atMs']<int(sys.argv[1]): continue
        key=(path,row['from'],row['upTo'])
        if row.get('failed') or row.get('unconfirmed'): pending.add(key)
        else: pending.discard(key)
print(len(pending))`;

// exec sees only the system PATH, without the user's own Python.
const python = (...args: string[]) => local(['bash','-c','exec ~/.local/bin/python3.11 "$@"','python3.11','-c',...args]);

// The default time limit: it runs from the admission, and a busy engine needs half a minute to start a process.
async function local(argv: string[]) {
  const r = await exec({argv});
  if (r.exitCode !== 0 || !r.stdout.trim() || r.truncated) throw Error('local probe failed');
  return r.stdout.trim();
}

export default async function main() {
  const time = Number(await now()), since = time - day;
  const date = moscowDay(time);
  const yesterday = moscowDay(since);
  const metrics: Record<string, number> = {}, faults: Record<string,string> = {};
  const probe = async (key: string, run: () => Promise<void>) => {
    try { await run(); } catch { faults[key] = `${key}: 1 failed probe`; }
  };
  let previous: any, tasks: any[] | undefined;
  await probe('baseline', async () => { previous = await state.get(yesterday); });
  const count = (key: string, n: number) => {
    metrics[key] = n;
    if (n) faults[key] = `${key}: ${n}`;
  };
  await probe('tools', async () => {
    const n = metrics.tools = Number(await python(tools));
    if (!n || n < previous?.tools) faults.tools = `tools: ${n}, yesterday ${previous?.tools ?? 'unknown'}`;
  });
  for (const [name,args] of Object.entries({session_list:{}, mailbox_list:{me}, goal_list:{topic}, search_sessions:{query:me}})) {
    await probe(name, async () => {
      const start = Number(await now());
      const result = parsed(await herder(name,args));
      const ms = metrics[name+'Ms'] = Number(await now()) - start;
      if (ms > 5000) faults[name] = `${name}: ${ms} ms (>5000)`;
      if (name === 'goal_list') {
        tasks = result.tasks.filter((t:any) => !['done','cancelled'].includes(t.state));
        const stale = tasks!.filter(t => t.at <= iso(since));
        metrics.stale = stale.length;
        const unattended = stale.filter(t => t.from !== me);
        if (unattended.length) faults.stale = `${unattended.length} unchanged for 24h: ${unattended.slice(0,5).map(t=>t.id).join(', ')}`;
      }
    });
  }
  await probe('process', async () => {
    const values = (await local(['ps','-C','herder-http','-o','pcpu=,rss=,etimes=','--sort=-etimes'])).split('\n')[0].split(/\s+/).map(Number);
    if (values.length !== 3 || !values.every(Number.isFinite)) throw Error('invalid ps');
    [metrics.cpuPercent, metrics.rssKiB, metrics.uptimeSec] = values;
  });
  const runs = async (args: any) => parsed(await herder('workflow_runs',{instance_ref:owner,...args})).runs;
  await probe('runs', async () => {
    // The engine caps each list at 500; frequent successful runs would hide failures.
    const recent = [];
    for (const state of ['failed','running','queued']) {
      for (const r of await runs({state,limit:500})) if (r.updated_at_ms >= since) recent.push(r);
    }
    const failed = recent.filter((r:any) => r.state === 'failed');
    const stuck = recent.filter((r:any) => ['running','queued'].includes(r.state) && r.updated_at_ms <= time-3600000);
    metrics.failed = failed.length;
    metrics.stuck = stuck.length;
    for (const r of [...failed,...stuck]) {
      const name = r.metadata.workflow_name ?? r.metadata.workflow;
      if (name === 'nightly-live-path') continue;
      const kind = r.state === 'failed' ? 'failed' : 'stuck';
      faults[`${kind}-${name}`] = `${name}: ${kind}, run ${r.id}, inactive ${Math.floor((time-r.updated_at_ms)/60000)} min`;
    }
  });
  // Consume the saved nightly verdict; never start a chat or repeat its steps.
  await probe('nightly', async () => {
    const [last] = await runs({name:'nightly-live-path',limit:1});
    const check = last?.result?.check;
    metrics.nightlyOK = Number(last?.updated_at_ms >= since && check?.kind === 'ok');
    if (!metrics.nightlyOK) faults.nightly = `nightly-live-path: 0 fresh passes; ${check?.step ?? last?.state ?? 'missing'} ${check?.code ?? ''}`;
  });
  await probe('undelivered', async () => count('undelivered',Number(await python(letters,String(since)))));
  await probe('grepmesh', async () => {
    const call = async (tool:string,args:any) => parsed(await mcp('mcp:shell:server-100:grepmesh',tool,args));
    const fleet = await call('list_locations',{hosts:'*'});
    if (fleet.error || fleet.partial || !fleet.host_status?.length) throw Error('incomplete discovery');
    // Bound both SQLite candidate selection and live traversal on the Linux servers.
    const servers = ['server-100','server-44','server-88'];
    const others = fleet.host_status.map((v:any)=>v.host_id).filter((id:string)=>!servers.includes(id));
    const bad:string[] = [];
    metrics.hosts = servers.length + others.length;
    for (const scope of [
      {hosts:servers,roots:['/etc'],path_globs:['**/hosts'],query:'localhost'},
      {hosts:others,query:'nightly-live-path.ts'},
    ]) {
      if (!scope.hosts.length) continue;
      let r = await call('search',{...scope,mode:'literal',max_matches:3,wait_ms:3000});
      const job_id = r.job_id;
      for (let attempt = 0; r.state === 'running' && job_id && attempt < 6; attempt++) {
        await sleep(5000);
        r = await call('search_status',{job_id});
      }
      if (r.state === 'running' || r.error) throw Error('incomplete');
      for (const id of scope.hosts) {
        const status = r.host_status.find((v:any)=>v.host_id === id);
        if (!status?.ok || status.error) bad.push(id);
      }
    }
    count('meshFailures',bad.length);
    if (bad.length) faults.meshFailures += ` hosts: ${bad.join(', ')}`;
  });
  const lines = Object.entries(metrics).map(([key,n]) => `${key}: ${n} (yesterday ${previous?.[key] ?? '—'})`);
  // If the list failed, defer writes until open items can be checked again.
  const notes: string[] = [];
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
  await herder('mailbox_post',{topic,me,to:['coordinator@agent-herder'],tag:'question',nonce:`${me}:${date}`,text});
  await state.set(date,metrics);
  return {date,metrics,faults,notes};
}
