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
// CI-mark deadlines are measured by their own saved workflow, not guessed by
// this daily check. A missing/stale receipt is not a new overdue reading.
export function ciMarksOverdueLine(receipt: any): string | undefined {
  if (!Array.isArray(receipt?.state)) return undefined;
  const rows = receipt.state.filter((r:any) => typeof r.key === "string" && r.key.startsWith("repo/")
    && typeof r.value?.verifiedAt === "number" && Array.isArray(r.value?.overdue));
  const names = [...new Set<string>(rows.flatMap((r:any) => r.value.overdue
    .filter((id:any) => typeof id === "string" && /^[a-z0-9-]{1,160}$/.test(id))
    .map((id:string) => r.key.slice(5) + ":" + id)))].sort();
  if (!names.length) return undefined;
  const visible = names.slice(0, 20);
  return `CI-метки: сроки прошли (последние подтверждённые отчёты): ${visible.join(", ")}${names.length > visible.length ? `; ещё ${names.length - visible.length}` : ""}`;
}


// Keep credentials and letter contents outside the workflow journal. Only counts leave the process.
const tools = `import pathlib,json,tomllib,urllib.request as u
c=tomllib.loads((pathlib.Path.home()/'.codex/config.toml').read_text())['mcp_servers']['agent-herder']
r=u.urlopen(u.Request(c['url'],json.dumps(dict(jsonrpc='2.0',id=1,method='tools/list',params={})).encode(),{**c['http_headers'],'Content-Type':'application/json','Accept':'application/json, text/event-stream'}),timeout=8)
print(len(json.load(r)['result']['tools']))`;
// Ignore sparse padding; count other malformed records while retaining readable wake evidence.
const letters = `import pathlib,json,sys
from collections import Counter
root=pathlib.Path.home()/'.local/state/agent-herder/channels/topics'
assert root.is_dir()
last={}
malformed=0
for path in root.glob('*.jsonl'):
    for line in path.open(errors='replace'):
        if not line.strip(' \\t\\r\\n'+chr(0)): continue
        try:
            row=json.loads(line)
            if not isinstance(row,dict): raise ValueError('not an object')
            if row.get('type')!='wake' or row['atMs']<int(sys.argv[1]): continue
            last[(path,row['from'],row['upTo'])]=row
        except (ValueError,TypeError,KeyError): malformed+=1
print(json.dumps(dict(failed=Counter(str(r['failed']) for r in last.values() if r.get('failed')),unconfirmed=sum(1 for r in last.values() if r.get('unconfirmed') and not r.get('failed')),malformed=malformed)))`;

// Letters herder held back because it could not tell the account or model of whom they named: its own fault, so counted.
const border = `import pathlib,json,sys
path=pathlib.Path.home()/'.local/state/agent-herder/channels/mail-border.jsonl'
rows=[]
if path.exists():
  for line in path.open(errors='replace'):
    try:
      row=json.loads(line)
      if isinstance(row,dict) and row.get('atMs',0)>=int(sys.argv[1]): rows.append(row)
    except ValueError: pass
from collections import Counter
print(json.dumps(dict(count=len(rows),members=Counter(str(r.get('member')) for r in rows).most_common(5))))`;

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
  && (name === me
    ? others.some(r => r.state === 'completed' && r.created_at_ms > run.updated_at_ms)
    : others.some(r => r.created_at_ms > run.created_at_ms) || (!saved.has(name) && !name.startsWith('autopilot')));

// Standing alone is not evidence of a documented dependency: all blocked items are "waits".
// Owner requests, expired deadlines and diagnostic notes remain actionable.
export const documentedWait = (task: any, time: number) => {
  if (task.state !== 'blocked' || task.standing !== 'waits' || task.needsOwner === true
      || typeof task.note !== 'string' || !/^(?:waits?|waiting) for\s+\S|^(?:жд[её]м|ожидаем)\s+\S/i.test(task.note.trim())) return false;
  if (task.due === undefined || task.due === null) return true;
  return typeof task.due === 'string' && /^\d{4}-\d{2}-\d{2}$/.test(task.due)
    ? task.due > iso(time).slice(0,10)
    : typeof task.due === 'string' && /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{3})?Z$/.test(task.due)
      && task.due.replace(/Z$/,task.due.length === 20 ? '.000Z' : 'Z') > iso(time);
};

const costDefaults = {manyCalls:30,smallOutputMedian:300,dearShare:.5,outlierMultiplier:5,planWeekShare:1,maxJobs:3};
const invisible = 'Job cost usage not visible; no outliers assessed.';
export function jobCostLines(jobs: any[], overrides?: any, weekCosts?: number[]): string[] {
  const settings = {...costDefaults,...overrides};
  if (!Array.isArray(jobs) || (overrides != null && !Object.keys(overrides).length)
    || !Object.values(settings).every(v => Number.isFinite(v) && Number(v) >= 0)) return [invisible];
  const median = (values: number[]) => {
    const sorted = values.filter(Number.isFinite).sort((a,b) => a-b);
    return sorted.length ? (sorted[Math.floor((sorted.length-1)/2)] + sorted[Math.ceil((sorted.length-1)/2)]) / 2 : NaN;
  };
  const baseline = median(weekCosts ?? jobs.map(j => j.apiUsd));
  return jobs.flatMap(j => {
    const entries = Object.entries<any>(j.models ?? {});
    const title = j.title || j.root || 'unnamed job';
    if (!Number.isFinite(j.apiUsd) || entries.some(([,m]) => m.unpriced))
      return [{cost:-1,line:`${title}: API value or usage not visible.`}];
    const dear = entries.find(([,m]) => m.calls >= settings.manyCalls
      && m.apiUsd > j.apiUsd * settings.dearShare
      && entries.some(([,other]) => other.calls > 0 && m.apiUsd / m.calls > other.apiUsd / other.calls))?.[1];
    const output = dear?.medianOutputTokens ?? dear?.averageOutputTokens;
    const buttons = Number.isFinite(output) && output < settings.smallOutputMedian;
    const plans = Object.values<number>(j.weekPercent ?? {});
    const high = j.apiUsd > baseline * settings.outlierMultiplier;
    const outlier = high && plans.some(p => p > settings.planWeekShare);
    const missing = (dear && !Number.isFinite(output)) || (high && !plans.length) || j.missing?.length;
    if (!buttons && !outlier && !(dear && missing) && !(high && !plans.length)) return [];
    const models = entries.map(([name,m]) => `${name} ${m.calls} calls, $${m.apiUsd.toFixed(2)}${buttons && m===dear ? `, ${m.medianOutputTokens == null ? 'average' : 'median'} ${Math.round(output)} output tokens` : ''}`).join('; ');
    const remedy = buttons ? 'let the cheap model press the buttons itself' : 'review the job scope and plan usage';
    return [{cost:buttons || outlier ? j.apiUsd : -1,line:`${title}: $${j.apiUsd.toFixed(2)} yesterday UTC; ${models || 'model usage not visible'}; ${missing ? 'some usage not visible; ' : ''}likely remedy: ${remedy}`}];
  }).sort((a,b) => b.cost-a.cost).slice(0,Math.min(costDefaults.maxJobs,settings.maxJobs)).map(r => r.line.replace(/[\r\n]+/g,' '));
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
  await probe('tools', 'tools/list over the MCP address of ~/.codex/config.toml', async (faults, told) => {
    const n = metrics.tools = Number(await python(tools));
    // #1887 deliberately consolidated the advertised catalogue from 89 to 63.
    if (previous?.tools === 89 && n === 63) told.push('tools: expected catalogue consolidation (89 → 63, #1887)');
    else if (!n || n < previous?.tools) faults.tools = `tools: ${n}, yesterday ${previous?.tools ?? 'unknown'}`;
  });
  for (const [name,args] of Object.entries({session_list:{}, mailbox_list:{me}, goal_list:{topic,all:true}, search_sessions:{query:me}})) {
    await probe(name, `herder ${name} ${JSON.stringify(args)}`, async (faults, told) => {
      const start = Number(await now());
      const select = name === 'goal_list' ? {tasks:[{
        id:true, from:true, state:true, standing:true, at:true, note:true, due:true, needsOwner:true, after:true,
      }]} as WorkflowReadSelection : {};
      const result = parsed(await herder(name,args,{select}));
      const ms = metrics[name+'Ms'] = Number(await now()) - start;
      if (ms > 5000) faults[name] = `${name}: ${ms} ms (>5000)`;
      if (name === 'goal_list') {
        tasks = result.tasks.filter((t:any) => !['done','cancelled'].includes(t.state));
        // The item clock does not advance when the last prerequisite closes.
        const cutoff = iso(since);
        const recentlyClosed = new Set<string>(result.tasks.filter((t:any) =>
          ['done','cancelled'].includes(t.state) && t.at > cutoff).map((t:any) => t.id.trim().toLowerCase()));
        const old = tasks!.filter(t => !['branch','decide','closed','after','later'].includes(t.standing)
          && t.at <= cutoff && !(t.state === 'open' && t.after?.some((id:string) => recentlyClosed.has(id.trim().toLowerCase()))));
        waiting = old.filter(t => documentedWait(t,time));
        const stale = old.filter(t => !waiting.includes(t));
        metrics.stale = stale.length;
        const unattended = stale.filter(t => t.from !== me);
        if (unattended.length) faults.stale = `${unattended.length} unchanged for 24h: ${unattended.slice(0,5).map(t=>t.id).join(', ')}`;
      }
    });
  }
  // The first page projects all authorized rows. Cost failures never file repairs.
  try {
    const pending = (reason:string) => /partial: more records pending|не полностью|ещё не прочитан|расход предварительный/.test(reason);
    costLines = ['Job cost usage still partial after 20 reads; no outliers assessed.'];
    for (let read=0; read<20; read++) {
      const report = parsed(await herder('session_list',{cost_days:7},{select:{jobCosts:{
        issues:true, weekCosts:true, jobs:[{missing:true}],
        yesterday:[{root:true,title:true,apiUsd:true,models:true,missing:true}],
      }}})).jobCosts;
      if (report?.issues?.some(pending) || [report?.jobs,report?.yesterday].some(rows =>
        rows?.some((job:any) => job.missing?.some(pending)))) continue;
      costLines = Array.isArray(report?.weekCosts)
        ? jobCostLines(report.yesterday,await state.get('jobCostSettings'),report.weekCosts) : [invisible];
      if (!costLines.length && report.issues?.length) costLines = ['Some job cost usage not visible.'];
      break;
    }
  } catch { costLines = [invisible]; }
  await probe('process', 'ps -C herder-http', async () => {
    const values = (await local(['ps','-C','herder-http','-o','pcpu=,rss=,etimes=','--sort=-etimes'])).split('\n')[0].split(/\s+/).map(Number);
    if (values.length !== 3 || !values.every(Number.isFinite)) throw Error('invalid ps');
    [metrics.cpuPercent, metrics.rssKiB, metrics.uptimeSec] = values;
  });
  const runs = async (args: any) => parsed(await herder('workflow_runs',{instance_ref:owner,...args})).runs;
  const memory = (await runs({name:'memory-tidy-daily',state:'completed',limit:1}).catch(() => []))[0]?.result?.projects ?? {};
  await probe('runs', 'herder workflow_runs', async (faults) => {
    const recent: any[] = [];
    for (const state of ['failed','running','queued']) {
      const updated_until_ms = state === 'failed' ? undefined : time-3600000;
      recent.push(...await runs({state,limit:500,view:'summary',updated_since_ms:since,updated_until_ms}));
    }
    const monitored = recent.filter((r:any) => (r.metadata?.workflow_name ?? r.metadata?.workflow) !== 'memory-tidy-daily');
    const failed = monitored.filter((r:any) => r.state === 'failed');
    const stuck = monitored.filter((r:any) => ['running','queued'].includes(r.state) && r.updated_at_ms <= time-3600000);
    metrics.failed = failed.length;
    metrics.stuck = stuck.length;
    const saved = new Set<string>(parsed(await herder('workflow_list',{instance_ref:owner},{select:{workflows:[{name:true}]}})).workflows.map((w:any) => w.name));
    const nameOf = (r:any) => r.metadata.workflow_name ?? r.metadata.workflow;
    const after = (r:any) => nameOf(r) === me ? r.updated_at_ms : r.created_at_ms;
    const replacements = new Map<string,any[]>();
    for (const r of [...failed,...stuck]) {
      const name = nameOf(r);
      if (name === 'nightly-live-path') continue;
      if (r.state === 'failed' && !replacements.has(name)) {
        const created_since_ms = 1 + Math.min(...failed.filter(x => nameOf(x) === name).map(after));
        replacements.set(name, !saved.has(name) && name !== me && !name.startsWith('autopilot') ? [] :
          await runs({name,limit:1,view:'summary',created_since_ms,newest_by_creation:true,...(name === me ? {state:'completed'} : {})}));
      }
      if (superseded(r,name,replacements.get(name) ?? [],saved)) continue;
      const kind = r.state === 'failed' ? 'failed' : 'stuck';
      faults[`${kind}-${name}`] = `${name}: ${kind}, run ${r.id}, inactive ${Math.floor((time-r.updated_at_ms)/60000)} min`;
    }
  });
  // Consume the saved nightly verdict; never start a chat or repeat its steps.
  await probe('nightly', 'herder workflow_runs nightly-live-path', async (faults) => {
    // The cron night runs on one instance and manual trials on others: the newest pass of any of them counts.
    const instances = parsed(await herder('discover_instances', {}, {select:{instances:[{instance_ref:true}]}})).instances ?? [];
    const candidates: any[] = [];
    for (const i of instances)
      for (const r of await runs({instance_ref:i.instance_ref,name:'nightly-live-path',limit:1,view:'verdict',updated_since_ms:since}).catch(() => [])) candidates.push(r);
    const [last] = candidates.sort((a,b) => b.updated_at_ms - a.updated_at_ms);
    const check = last?.result?.check;
    metrics.nightlyOK = Number(last?.updated_at_ms >= since && check?.kind === 'ok');
    if (!metrics.nightlyOK) faults.nightly = `nightly-live-path: 0 fresh passes; ${check?.step ?? last?.state ?? 'missing'} ${check?.code ?? ''}`;
  });
  // Some sessions can never be woken from here, so only more of them than yesterday is a fault.
  await probe('undelivered', 'the wake lines of the mailbox files', async (faults) => {
    const {failed,unconfirmed,malformed=0} = JSON.parse(await python(letters,String(since)));
    const n = metrics.undelivered = Object.values<number>(failed).reduce((a,b) => a + b, 0);
    metrics.unconfirmed = unconfirmed;
    metrics.journalMalformed = malformed;
    if (malformed) faults.undeliveredJournal = `${malformed} malformed mailbox journal lines; readable wake counts retained`;
    if (n > previous?.undelivered) faults.undelivered = `undelivered: ${n}, yesterday ${previous.undelivered}: ${reason(JSON.stringify(failed))}`;
  });
  // Every case is herder's own fault; a repair ends when the next day counts none.
  await probe('mailBorder', 'the mail border journal', async (faults) => {
    const {count,members} = JSON.parse(await python(border,String(since)));
    const n = metrics.mailBorder = count;
    if (n) faults.mailBorder = `mailBorder: ${n} letters to a member whose account or model herder does not know: ${members.map(([member,times]:any)=>`${member} (${times})`).join(', ')}`;
  });
  await probe('grepmesh', 'grepmesh bounded Linux and discovered peer searches', async (faults,notes) => {
    const call = async (tool:string,args:any) => {
      let r = parsed(await mcp('mcp:shell:server-100:grepmesh',tool,args));
      for (let i = 0, id = continuation(r); id && i < 6; i++, id = continuation(r))
        r = parsed(await mcp('mcp:shell:server-100:grepmesh',tool,{bezhands_continue:{id}}));
      if (r?.status === 'working') throw Error('unresolved transport continuation');
      return r;
    };
    const servers = ['server-100','server-44','server-88'];
    const fleet = await call('list_locations',{hosts:'*'});
    const discovered: any[] = fleet?.host_status;
    if (fleet?.error || fleet?.partial || fleet?.state === 'running' || !Array.isArray(discovered) || !discovered.length
        || discovered.some(h => typeof h?.host_id !== 'string' || !h.host_id))
      throw Error('incomplete discovery');
    const others = [...new Set<string>(discovered.map(h=>h.host_id))].filter(id=>!servers.includes(id));
    const bad: Record<string,string> = {}, partial = new Set<string>(), bounded: Record<string,string> = {};
    const fail = (id:string,why:any) => { bad[id] = reason(why); };
    for (const id of servers) if (!discovered.some(h=>h.host_id === id)) fail(id,'missing discovery status');
    for (const h of discovered) {
      if (h.state === 'partial') { partial.add(h.host_id); fail(h.host_id,h.error ?? 'partial discovery'); }
      else if (h.ok !== true || h.error) fail(h.host_id,h.error ?? h.state ?? 'unknown discovery status');
    }
    metrics.hosts = servers.length + others.length;
    for (const scope of [
      {hosts:servers,roots:['/etc'],path_globs:['**/hosts'],query:'localhost'},
      {hosts:others,query:'nightly-live-path.ts'},
    ]) {
      if (!scope.hosts.length) continue;
      try {
        let r = await call('search',{...scope,mode:'literal',max_matches:3,wait_ms:3000});
        const job_id = r?.job_id;
        for (let attempt = 0; r?.state === 'running' && job_id && attempt < 6; attempt++) {
          await sleep(5000);
          r = await call('search_status',{job_id});
        }
        if (!r || r.state === 'running' || r.error || !Array.isArray(r.host_status))
          throw Error(r?.error ?? r?.state ?? 'no complete search answer');
        const hasPartial = scope.hosts.some(id => r.host_status.some((h:any)=>h.host_id === id && h.state === 'partial'));
        for (const id of scope.hosts) {
          const rows = r.host_status.filter((h:any)=>h.host_id === id);
          if (!rows.length) { fail(id,'missing host status'); continue; }
          const incomplete = rows.find((h:any)=>h.state === 'partial');
          if (incomplete) {
            const why = reason(incomplete.error ?? 'partial search');
            // A limit hit means the answer is already full: oversized bodies were skipped by
            // policy, so nothing the probe asked for is missing. Deadline partials stay faults.
            if (/hit limit/i.test(why)) bounded[id] = why;
            else { partial.add(id); fail(id,why); }
            continue;
          }
          const broken = rows.find((h:any)=>h.ok !== true || h.error || h.state === 'running');
          if (broken) fail(id,broken.error ?? broken.state ?? 'unknown host status');
          // A group-level incomplete index without an accountable partial row also isn't proof.
          else if ((r.partial || r.index_complete === false) && !hasPartial) {
            partial.add(id); fail(id,'incomplete search result');
          }
        }
      } catch (e) {
        for (const id of scope.hosts) fail(id,e);
      }
    }
    metrics.meshPartial = partial.size;
    if (partial.size) notes.push(`GrepMesh out of time on ${[...partial].map(id=>`${id} (${bad[id]})`).join(', ')}`);
    metrics.meshBounded = Object.keys(bounded).length;
    if (metrics.meshBounded) notes.push(`GrepMesh found enough and skipped oversized bodies on ${Object.entries(bounded).map(([id,why])=>`${id} (${why})`).join(', ')}`);
    metrics.meshFailures = Object.keys(bad).length;
    if (metrics.meshFailures) faults.meshFailures = `meshFailures: ${Object.entries(bad).map(([id,why])=>`${id} (${why})`).join(', ')}`;
  });
  const fresh = metrics.uptimeSec < 900 ? ['cpuPercent','rssKiB'] : [];
  const lines = Object.entries(metrics).map(([key,n]) => `${key}: ${n} (${fresh.includes(key) ? 'just restarted' : `yesterday ${previous?.[key] ?? '—'}`})`);
  // The mailbox refuses a letter over 16 KiB.
  const told = waiting.slice(0,20).map(t => `${t.id} (${t.note.trim().slice(0,120)})`);
  if (waiting.length > told.length) told.push(`${waiting.length - told.length} more`);
  if (told.length) lines.push(`waiting: ${told.join('; ')}`);
  lines.push(...costLines);
  // Read only the bounded projection of CI-marks' saved receipt; an absent workflow is fine.
  try {
    const marks = parsed(await herder('workflow_state_list',{name:'ci-marks'},{select:{state:[{key:true,value:{overdue:true,verifiedAt:true}}]}}));
    const line = ciMarksOverdueLine(marks);
    if (line) lines.push(line);
  } catch { /* No receipt: do not invent deadlines or a repair task. */ }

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
