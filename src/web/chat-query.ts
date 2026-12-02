import {sessionListWindow} from "./session-list-window.js";
import {sessionPinKey} from "../web-ui/session-pins.js";
import {compareSessions, matchesSessionQuery, projectFor, sessionKey, type SessionListSession} from "../web-ui/session-list.js";

import {chatFilters, type ChatOptions} from "../chat-filters.js";
import {WORKING_STATUSES} from "../web-ui/session-list-scope.js";

const unique = (values:string[]) => [...new Set(values.filter(Boolean))].sort();

export function queryChats(rows:SessionListSession[], params:URLSearchParams, hosts:ChatOptions["hosts"], now:number) {
  const index=new Map(rows.map(row=>[sessionKey(row),row]));
  const projects=new Map(rows.map(row=>[sessionKey(row),projectFor(row,index)]));
  const options:ChatOptions={hosts,cwds:unique(rows.map(r=>r.cwd)),projects:unique([...projects.values()]),harnesses:unique(rows.map(r=>r.harness))};
  const applied=chatFilters(params,options);
  const base=rows.filter(row=>{
    if(applied.hostId && row.hostId && row.hostId!==applied.hostId) return false;
    if(applied.cwd && row.cwd && row.cwd!==applied.cwd) return false;
    if(applied.project && row.cwd && projects.get(sessionKey(row))!==applied.project) return false;
    if(!applied.showAll && ["stopped","completed","error"].includes(row.status)) return false;
    if(applied.scope==="running" && row.status!=="running") return false;
    const age=now-Date.parse(row.lastActivity);
    if(applied.scope==="recent" && age>86400000 && row.status!=="running") return false;
    return matchesSessionQuery(row,applied.search);
  });
  const byStatus=(r:SessionListSession)=>applied.status==="all" || (applied.status==="working" ? WORKING_STATUSES.includes(r.status) : r.status==="idle");
  const forHarness=base.filter(r=>!applied.harness || applied.harness===r.harness);
  const counts=new Map<string,number>();
  for(const row of base.filter(byStatus)) counts.set(row.harness,(counts.get(row.harness)??0)+1);
  const pinOrder=new Map(params.getAll("pin").map((key,index)=>[key,index]));
  const rank=(row:SessionListSession)=>pinOrder.get(sessionPinKey(row)??"")??Number.MAX_SAFE_INTEGER;
  const filtered=forHarness.filter(byStatus).sort((a,b)=>rank(a)-rank(b)||compareSessions(a,b,applied.sort));
  const limit=Math.max(1,Math.min(500,Math.floor(Number(params.get("limit")) || 100)));
  const offset=Math.max(0,Math.floor(Number(params.get("cursor")) || 0));
  const sessions=sessionListWindow(filtered.slice(offset,offset+limit),limit);
  const next=offset+sessions.length;
  return {sessions,total:filtered.length,nextCursor:next<filtered.length?String(next):null,options,applied,
    counts:{total:forHarness.length,working:forHarness.filter(r=>WORKING_STATUSES.includes(r.status)).length,waiting:forHarness.filter(r=>r.status==="idle").length,
      byHarness:[...counts].sort(([a],[b])=>a.localeCompare(b)).map(([harness,count])=>({harness,count}))}};
}
export type ChatPage = ReturnType<typeof queryChats> & {warming:boolean;partial?:boolean};
