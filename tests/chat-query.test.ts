import {describe,it,expect,vi} from "vitest";
import {queryChats} from "../src/web/chat-query.js";
import {rescanChats} from "../src/web/chat-rescan.js";
import {applyChatActivity} from "../src/web/chat-inventory.js";
import {parseActiveActivity} from "../src/web-ui/active-activity.js";
import {renderToStaticMarkup} from "react-dom/server";
import {createElement} from "react";
import {SessionQuickFilters} from "../src/web-ui/session-list-quick-filters.js";

const now = Date.parse("2026-11-30T12:00:00Z");
const hosts=[{hostId:"100",label:"Сервер 100"}];
const row=(id:string,status="idle",harness="codex")=>({id,status,harness,title:id,cwd:"/work",lastActivity:new Date(now).toISOString(),hostId:"100"});
describe("Chats inventory",()=>{
  it("clears stale filter values before querying and returns the applied controls",()=>{
    const page=queryChats([row("a")],new URLSearchParams("host=88&project=missing&harness=gone&folder=/missing"),hosts,now);
    expect(page.applied).toMatchObject({hostId:"",cwd:"",project:"",harness:""});
    expect(page.total).toBe(1);
  });
  it("searches, sorts, counts and pages the full matching inventory",()=>{
    const rows=[...Array.from({length:105},(_,i)=>row("other"+i)),row("target-b"),row("target-a","running")];
    const params=new URLSearchParams("search=target&folder=/work&host=100&sort=title&limit=1");
    const first=queryChats(rows,params,hosts,now);
    expect(first.sessions.map(r=>r.id)).toEqual(["target-a"]);
    expect(first.counts).toMatchObject({working:1,waiting:1,total:2});
    params.set("cursor",first.nextCursor!);
    expect(queryChats(rows,params,hosts,now).sessions.map(r=>r.id)).toEqual(["target-b"]);
  });
  it("includes confirmed native turns before filtering and counting",()=>{
    const sessions=applyChatActivity([row("known"),row("stale","running")],parseActiveActivity({partial:true,sessions:["known","outside-window"].map(id=>({id,harness:"codex",runtimeHostId:"100",status:"running",activity:{state:"active"}}))}),"100");
    expect(sessions.find(s=>s.id==="stale")?.status).toBe("unknown");
    const page=queryChats(sessions,new URLSearchParams("status=working"),hosts,now);
    expect(page.counts.working).toBe(2);expect(page.sessions).toHaveLength(2);
  });
  it("continues scanning after unknown and failing harnesses",async()=>{
    const refreshSessions=vi.fn(async()=>[]);
    const results=await rescanChats(new Map([["broken",{fullScan:async()=>{throw Error();}}],["codex",{}]]) as never,{
      listSessionsFast:()=>({sessions:[row("old","idle","missing")]}),refreshSessions,
      nativeInventorySnapshot:()=>({failures:{},sources:{codex:{},broken:{}}}),
    } as never);
    expect(results).toEqual([{harness:"broken",status:"error"},{harness:"codex",status:"ok"},{harness:"missing",status:"skipped:unknown"}]);
    expect(refreshSessions).toHaveBeenCalledOnce();
  });
  it("defaults to running plus recent, keeps unknown dates, and omits empty chips",()=>{
    const old="2025-11-01T00:00:00Z";
    const rows=[{...row("1"),lastActivity:old},{...row("2","running"),lastActivity:old},{...row("3","unknown"),lastActivity:""},row("4")];
    expect(queryChats(rows,new URLSearchParams(),hosts,now).sessions.map(r=>r.id).sort()).toEqual(["2","3","4"]);
    const html=renderToStaticMarkup(createElement(SessionQuickFilters,{counts:{total:1,waiting:0,working:1,byHarness:[]},status:"working",harness:"",onStatusChange:()=>{},onHarnessChange:()=>{}}));
    expect(html).toContain("Работают");expect(html).not.toContain("Ждут задачи");
  });

  it("keeps the working chip visible at zero and counts needs-input as working", () => {
    const html = renderToStaticMarkup(createElement(SessionQuickFilters, { counts: { total: 0, waiting: 0, working: 0, byHarness: [] }, status: "all", harness: "", onStatusChange: () => {}, onHarnessChange: () => {} }));
    expect(html).toContain("Работают");
    expect(queryChats([row("needs", "needs_input")], new URLSearchParams("status=working"), hosts, now).counts.working).toBe(1);
  });

  it("exposes browser and cloud harness labels", () => {
    const html = renderToStaticMarkup(createElement(SessionQuickFilters, { counts: { total: 3, waiting: 3, working: 0, byHarness: [{ harness: "chatgpt", count: 1 }, { harness: "claude-web", count: 1 }, { harness: "codex-cloud", count: 1 }] }, status: "all", harness: "", onStatusChange: () => {}, onHarnessChange: () => {} }));
    expect(html).toContain("ChatGPT");
    expect(html).toContain("Claude Web");
    expect(html).toContain("Codex Cloud");
  });
});
