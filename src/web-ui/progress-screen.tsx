import sharedTokens from "./tokens.css?raw";
import sharedDesign from "./design.css?raw";
import React from "react";
import {storedCopyLabel, type SessionViewCache} from "./fleet/view-cache.js";
import page from "../../crates/herder/src/mcp/transport/progress.html?raw";
import viewPart from "../../crates/herder/src/mcp/transport/progress-view.html?raw";
import inspectorPart from "../../crates/herder/src/mcp/transport/item-inspector.html?raw";
import boardPart from "../../crates/herder/src/mcp/transport/progress-board.html?raw";
import waitsPart from "../../crates/herder/src/mcp/transport/waits.html?raw";
import "./progress-screen.css";

type Params = Record<string, unknown>;
export type BoardMessage = { jsonrpc?: unknown; id?: number; method?: unknown; params?: Params };
/** Что делать с сообщением доски. */
export type BoardStep =
  | { kind: "reply"; id: number; result: unknown }
  | { kind: "refuse"; id: number; message: string }
  | { kind: "filters"; hidden: string[] }
  | { kind: "call"; id: number; url: string; init: RequestInit }
  | { kind: "open"; id: number; url: string }
  | { kind: "height"; height: number }
  | { kind: "plan"; topic: string; view: string; waits: boolean }
  | { kind: "none" };

const PALETTE = { "--panel": "--surface-1", "--ink": "--text", "--dim": "--muted", "--line": "--border", "--hot": "--accent", "--bad": "--status-error", "--ok": "--status-done", "--wait": "--status-waiting" };

/** Адрес плана проекта: `/unfinished?plan=<проект>`; карта «кто кого ждёт»: `?view=waits`. */
export function planAddress(href: string, topic: string, waits = false): string {
  const url = new URL(href);
  if (topic) url.searchParams.set("plan", topic); else url.searchParams.delete("plan");
  if (waits) url.searchParams.set("view", "waits"); else url.searchParams.delete("view");
  return url.href;
}

/** Тема и цвета пастуха под именами доски. */
export function boardContext(theme: string | undefined, colour: (name: string) => string) {
  const variables = Object.fromEntries(Object.entries(PALETTE).map(([own, ours]) => [own, colour(ours).trim()]).filter(([, value]) => value));
  return { theme: theme === "light" ? "light" : "dark", styles: { variables } };
}

/** Чтение идёт GET, ответ владельца POST: смотреть доску можно и без права отвечать. */
export function boardRequest(name: unknown, args: Params): { url: string; init: RequestInit } {
  const shared: RequestInit = { credentials: "same-origin", cache: "no-store" };
  if (name === "goal_set") return { url: "/api/progress", init: { ...shared, method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(args) } };
  return { url: `/api/progress?${new URLSearchParams({ tool: String(name), arguments: JSON.stringify(args) })}`, init: shared };
}

export function boardStep(message: BoardMessage, context: ReturnType<typeof boardContext>): BoardStep {
  if (message?.jsonrpc !== "2.0") return { kind: "none" };
  const { id, method, params = {} } = message;
  if (method === "ui/notifications/size-changed") {
    const height = Number(params.height);
    return Number.isFinite(height) && height > 0 ? { kind: "height", height: Math.ceil(height) } : { kind: "none" };
  }
  if (method === "herder/plan") return { kind: "plan", topic: String(params.topic ?? ""), view: String(params.view ?? ""), waits: params.waits === true };
  if (id === undefined || typeof method !== "string") return { kind: "none" };
  if (method === "herder/progress-filters" && Array.isArray(params.hidden)) {
    return { kind: "filters", hidden: params.hidden.filter((value): value is string => typeof value === "string") };
  }
  if (id === undefined || typeof method !== "string") return { kind: "none" };
  if (method === "ui/initialize") return { kind: "reply", id, result: {
    protocolVersion: params.protocolVersion, hostInfo: { name: "agent-herder", version: "1.0.0" },
    hostCapabilities: { serverTools: {}, openLinks: {} }, hostContext: context,
  } };
  if (method === "tools/call") return { kind: "call", id, ...boardRequest(params.name, (params.arguments ?? {}) as Params) };
  if (method === "ui/open-link" && String(params.url).startsWith("https://")) return { kind: "open", id, url: String(params.url) };
  return { kind: "refuse", id, message: "Method not found" };
}

export const failureText = (status: number): string => status === 401 || status === 403
  ? "нужен вход владельца, обновите страницу и войдите" : `ошибка ${status}`;

const readContext = () => {
  const root = document.documentElement, styles = getComputedStyle(root);
  return boardContext(root.dataset.theme, (name) => styles.getPropertyValue(name));
};

// Send a read-only first paint without completing the outstanding RPC;
// the ordinary live reply still owns reconciliation.
const cachedBoardPage=boardPart.replace('const HEARD = {',`const HEARD = {
  "herder/stored-tasks": p => { if (!got.tasks) { got.tasks = p.tasks; everywhere = p.topics; stamp = p.savedAt; draw(); } },`);
const boardTasksKey=['work-board','tasks'] as const;
type BoardCopy={tasks:Params[];topics:string[]};
function pickBoard(row:Params,keys:string):Params {
 return Object.fromEntries(keys.split(' ').filter(k=>['string','number','boolean'].includes(typeof row[k])).map(k=>[k,row[k]]));
}
function boardObject(value:unknown):Params {
 return value&&typeof value==='object'?value as Params:{};
}
function strings(value:unknown):string[] {
 return Array.isArray(value)?value.filter((entry):entry is string=>typeof entry==='string'):[];
}
export function cacheableBoard(result:unknown):BoardCopy|undefined {
 const answer=boardObject(result);
 if(answer.isError!==false)return;
 let raw=answer.structuredContent;
 if(!raw&&Array.isArray(answer.content)){
  const text=answer.content.find(entry=>entry?.type==='text')?.text;
  try {raw=JSON.parse(text);}catch{return;}
 }
 const {tasks,topics}=boardObject(raw);
 if(!Array.isArray(tasks))return;
 const line=(value:unknown)=>typeof value==='string'?value.split('\n').find(row=>row.trim())?.slice(0,220):undefined;
 return {topics:strings(topics),tasks:tasks.filter(row=>row&&row.standing!=='closed').map(task=>{
  const row=boardObject(task);
  const question=boardObject(row.question),answered=boardObject(row.answered);
  return {...pickBoard(row,'id topic title at state assignee standing needsOwner level need parent until due notStarted size'),
   text:row.title?undefined:line(row.text),note:line(row.note),after:strings(row.after),path:strings(row.path),followers:strings(row.followers),
   models:Array.isArray(row.models)&&row.models.length?['']:[],
   measure:row.measure?pickBoard(boardObject(row.measure),'what start now target'):undefined,
   children:row.children?pickBoard(boardObject(row.children),'active open done stuck'):undefined,
   question:row.question?{...pickBoard(question,'text'),options:strings(question.options)}:undefined,
   answered:row.answered?{...pickBoard(answered,'text answer'),options:strings(answered.options)}:undefined};
 })};
}

export function ProgressBoard({cache,scope}:{cache?:SessionViewCache;scope?:string}={}): React.ReactElement {
  const frame = React.useRef<HTMLIFrameElement>(null);
  const [height, setHeight] = React.useState(420);
  const [ready,setReady]=React.useState(false),[copyTime,setCopyTime]=React.useState<number>();
  const freshTasks=React.useRef(false),activeCopy=React.useRef(false),scopeRef=React.useRef(scope);
  scopeRef.current=scope;
  React.useEffect(()=>{
    if(!ready||!scope||!cache)return;
    let active=true;
    void cache.get<BoardCopy>(scope,boardTasksKey).then(copy=>{
      if(!active||freshTasks.current||!copy)return;
      activeCopy.current=true;setCopyTime(copy.savedAt);
      frame.current?.contentWindow?.postMessage({jsonrpc:"2.0",method:"herder/stored-tasks",params:{...copy.value,savedAt:copy.savedAt}},"*");
    });
    return ()=>{active=false;};
  },[cache,scope,ready]);
  const [theme, setTheme] = React.useState(() => document.documentElement.dataset.theme);
  React.useEffect(() => {
    const controller=new AbortController();
    const send = (message: object) => frame.current?.contentWindow?.postMessage({ jsonrpc: "2.0", ...message }, "*");
    const refuse = (id: number, message: string) => send({ id, error: { code: -32000, message } });
    const hear = async (event: MessageEvent) => {
      if (!frame.current || event.source !== frame.current.contentWindow) return;
      const step = boardStep(event.data as BoardMessage, readContext());
      if (step.kind === "height") setHeight(step.height);
      if (step.kind === "plan") {
        history.replaceState(history.state, "", planAddress(window.location.href, step.topic, step.waits));
        // Рамка доски без своего хранилища: вид плана помнит страница.
        try { localStorage.setItem("herder-plan-view", step.view); } catch { /* запомнится до перезагрузки */ }
      }
      if (step.kind === "filters") {
        try { localStorage.setItem("herder-progress-hidden-states", JSON.stringify(step.hidden)); } catch { /* выбор действует до перезагрузки */ }
      }
      if (step.kind === "reply") {
        setReady(true);
        send({ id: step.id, result: step.result });
        const asked = new URLSearchParams(window.location.search), topic = asked.get("plan");
        let view: string | null = asked.get("view");
        let hidden: string | null = null;
        try {
          view ??= localStorage.getItem("herder-plan-view");
          hidden = localStorage.getItem("herder-progress-hidden-states");
        } catch { /* вид по ширине экрана */ }
        if (topic || view || hidden) send({ method: "ui/notifications/tool-input", params: { arguments: { topic, view, hidden } } });
      }
      if (step.kind === "refuse") refuse(step.id, step.message);
      if (step.kind === "open") { window.open(step.url, "_blank", "noopener"); send({ id: step.id, result: {} }); }
      if (step.kind !== "call") return;
      if(activeCopy.current&&step.init.method==="POST"){refuse(step.id,"Пока показана сохранённая копия. Дождитесь свежего списка.");return;}
      const requestedScope=scopeRef.current;
      const tool=new URL(step.url,location.origin).searchParams;
      const primary=tool.get("tool")==="goal_list"&&tool.get("arguments")==='{"brief":false,"recentGoals":true}';
      try {
        const response = await fetch(step.url, {...step.init, signal:controller.signal});
        if (!response.ok) {refuse(step.id, failureText(response.status));return;}
        const result=await response.json();
        if(controller.signal.aborted)return;
        if(primary){
          const copy=cacheableBoard(result);
          if(copy){
            freshTasks.current=true;activeCopy.current=false;setCopyTime(undefined);
            if(requestedScope&&requestedScope===scopeRef.current)void cache?.put(requestedScope,boardTasksKey,copy);
          }
        }
        send({ id: step.id, result });
      } catch {
        if(!controller.signal.aborted)refuse(step.id, "нет связи с пастухом");
      }
    };
    const repaint = new MutationObserver(() => {
      setTheme(document.documentElement.dataset.theme);
      send({ method: "ui/notifications/host-context-changed", params: readContext() });
    });
    repaint.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
    window.addEventListener("message", hear);
    // Только теперь: доска здоровается сразу, и без слушателя её приветствие пропало бы.
    if (frame.current) frame.current.srcdoc = page.replace("</head>", `<style>
${sharedTokens}
${sharedDesign}
</style></head>`) + viewPart + inspectorPart + cachedBoardPage + waitsPart;
    return () => { controller.abort();window.removeEventListener("message", hear); repaint.disconnect(); };
  }, []);
  return <>
    {copyTime!==undefined&&<p className="cached-view-notice" role="status">{storedCopyLabel(copyTime)}</p>}
    <iframe ref={frame} title="Общий список дел" sandbox="allow-scripts" style={{ height, colorScheme: theme === "light" ? "light" : "dark" }} />
  </>;
}


/** Events may arrive faster than a native history read. Keep that read current until it settles; only explicit
 * reloads or session changes supersede it. An event during the read asks for one more read; a timer poll does not. */
