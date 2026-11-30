import { hostname } from "node:os";
import { listActiveSessions } from "../mcp/active-session-tools.js";
import type { FleetCabinetService } from "../mesh/fleet-service.js";
import { mergeActiveActivity, parseActiveActivity } from "../web-ui/active-activity.js";
import { directorySession } from "../web-ui/fleet/session-directory.js";
import { sessionKey, type SessionListSession } from "../web-ui/session-list.js";
import type { ChatOptions } from "../chat-filters.js";
import { queryChats } from "./chat-query.js";

export function applyChatActivity(rows: SessionListSession[], live: ReturnType<typeof parseActiveActivity> | undefined, local: string) {
  const localTurns = new Set(live?.confirmed.filter(turn => turn.runtimeHostId === local).map(sessionKey));
  const catalog = rows.map(row => ({
    ...row,
    // A work-directory projection may name a different host from the turn's executor.
    hostId: !row.remote && localTurns.has(sessionKey(row)) ? local : row.hostId,
    status: live && row.status === "running" ? "unknown" : row.status,
  }));
  return mergeActiveActivity(catalog, live?.confirmed ?? [], {hostId: local});
}

async function readDirectory(service: FleetCabinetService, local: string) {
  const rows = new Map<string, SessionListSession>();
  const hosts = new Map<string, ChatOptions["hosts"][number]>();
  const seen = new Set<string>();
  let partial = false;
  let cursors: Record<string, string> | undefined;
  do {
    const page = await service.inventory({cursors});
    cursors = {};
    for (const host of page.hosts) hosts.set(host.hostId, {hostId:host.hostId, label:host.label});
    for (const p of page.pages) {
      const host = page.hosts.find(h => h.hostId === p.hostId);
      if (!host) continue;
      partial ||= p.partial;
      for (const item of p.sessions) {
        const row = directorySession(item, host, local);
        rows.set(sessionKey(row), row);
      }
      if (p.nextCursor) {
        const key = JSON.stringify([p.hostId,p.nextCursor]);
        if (seen.has(key)) partial = true;
        else {seen.add(key); cursors[p.hostId] = p.nextCursor;}
      }
    }
  } while (Object.keys(cursors).length);
  return {rows, hosts, partial};
}

// Share a directory read only inside the service that authenticated this owner.
// Local rows and current turns can be rendered while an offline peer times out.
type Directory = Awaited<ReturnType<typeof readDirectory>>;
type CachedDirectory = {at:number; value?:Directory; pending?:Promise<void>};
const directories = new WeakMap<FleetCabinetService, CachedDirectory>();
async function directoryFor(service: FleetCabinetService, local: string) {
  const cache: CachedDirectory = directories.get(service) ?? {at:0};
  directories.set(service,cache);
  if (!cache.pending && Date.now()-cache.at >= 30_000) {
    cache.pending = readDirectory(service,local).then(value => { cache.value = value; })
      .catch(() => { if(cache.value) cache.value.partial = true; })
      .finally(() => {cache.at = Date.now(); cache.pending = undefined;});
  }
  if (!cache.value && cache.pending) {
    let timer: NodeJS.Timeout | undefined;
    try { await Promise.race([cache.pending, new Promise<void>(resolve => {timer = setTimeout(resolve,750);})]); }
    finally {clearTimeout(timer);}
  }
  return {value:cache.value, warming:!cache.value && !!cache.pending};
}

export async function chatInventory(params: URLSearchParams, snapshot: {sessions: SessionListSession[]; warming:boolean}, service?: FleetCabinetService) {
  const local = hostname();
  const [live, directory] = await Promise.all([
    listActiveSessions({}).then(parseActiveActivity).catch(() => undefined),
    service ? directoryFor(service,local) : undefined,
  ]);
  const rows = new Map(directory?.value?.rows);
  const hosts = new Map(directory?.value?.hosts);
  for (const session of snapshot.sessions) {
    const hostId = session.hostId && session.hostId !== "localhost" ? session.hostId : local;
    const row = {...session, hostId, hostLabel:hosts.get(hostId)?.label ?? session.hostLabel};
    rows.set(sessionKey(row), row);
  }
  const merged = applyChatActivity([...rows.values()],live,local);
  for (const row of merged) if (row.hostId && !hosts.has(row.hostId))
    hosts.set(row.hostId,{hostId:row.hostId,label:row.hostLabel ?? row.hostId});
  return {...queryChats(merged,params,[...hosts.values()],Date.now()), warming:snapshot.warming || !!directory?.warming,
    partial:!!directory && (!directory.value || directory.value.partial) || !live || live.partial};
}
