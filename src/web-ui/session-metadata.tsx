import React from "react";
import sharedTokens from "./tokens.css?raw";
import sharedDesign from "./design.css?raw";
import page from "../../crates/herder/src/mcp/transport/progress.html?raw";
import activityPart from "../../crates/herder/src/mcp/transport/progress-activity.html?raw";
import waitsPart from "../../crates/herder/src/mcp/transport/waits.html?raw";
import "./app-crash.css";
import "./unfinished-work.css";
import "./progress-screen.css";
import { relativeTimeRu, sessionKey as keyOf } from "./session-list.js";
import { harnessLabel } from "./session-list-quick-filters.js";
import { readPanelLayout, writePanelLayout } from "./ui-layout.js";
import type { HerderSession } from "./session-activity-panel.js";
import type { SessionMessageView } from "../types/index.js";
import { storedCopyLabel, type SessionViewCache, type StoredCopy } from "./fleet/view-cache.js";
import { cacheableChatPage, cacheableMessages, cacheableChatRow } from "./session-sidebar.js";
import { normalizeSessionMessages } from "./session-message-normalize.js";

/**
 * The metadata of one session: the project, the goal and the stage.
 *
 * The panel stores labels independently of native titles and reports
 * honestly whether the native name changed.
 */
export interface SessionMetadataLabel {
  project?: string;
  goal?: string;
  stage?: string;
}

/** The answer of POST /api/sessions/label: the label is stored even when the name is not changed. */
export interface SessionLabelSaveAnswer {
  ok?: boolean;
  title?: string;
  nativeTitle?: string;
  renamed?: boolean;
  renameError?: string;
  error?: string;
}

/** What the panel shows after a save: the text and whether it is a failure. */
export interface SessionLabelSaveOutcome {
  message: string;
  failed: boolean;
}

/**
 * The outcome of a save follows the field `renamed`, not the presence of an
 * error: a harness without a native rename channel still stores the label,
 * so the panel says so calmly instead of crying about a failure.
 */
export function sessionLabelSaveOutcome(answer: SessionLabelSaveAnswer, status: number): SessionLabelSaveOutcome {
  const accepted = status >= 200 && status < 300;
  if (!accepted || answer.ok !== true) {
    return { failed: true, message: answer.error || `Не удалось сохранить метку (${status}).` };
  }
  if (answer.renamed === true) {
    return { failed: false, message: `Сохранено. Название сессии: «${answer.nativeTitle ?? answer.title ?? ""}».` };
  }
  const reason = answer.renameError?.trim() ? answer.renameError : "у среды нет нативного канала переименования";
  return { failed: false, message: `Метка сохранена. Имя сессии не изменилось — ${reason}` };
}

/** The line under the fields: a calm hint for a stored label, an error only for a real refusal. */
export function SessionLabelNotice({ message, failed }: { message: string; failed: boolean }): React.ReactElement {
  return (
    <small className={failed ? "autopilot-error" : "settings-hint"} role={failed ? "alert" : "status"}>
      {message}
    </small>
  );
}

interface SessionMetadataProps {
  sessionId: string;
  harness: string;
  hostId: string;
  verified: boolean;
  renameVerified?: boolean;
}

type LabelField = keyof SessionMetadataLabel;
type LabelDraft = Required<SessionMetadataLabel>;
const LABEL_FIELDS = ["project", "goal", "stage"] as const;
const EMPTY_LABEL: LabelDraft = {project:"",goal:"",stage:""};

export function sessionLabelPath(target: Omit<SessionMetadataProps,"verified"|"renameVerified">): string {
  return "/api/sessions/label?" + new URLSearchParams({sessionId:target.sessionId,harness:target.harness,hostId:target.hostId});
}
export function mergeLoadedLabel(draft:LabelDraft, label:SessionMetadataLabel, edited:ReadonlySet<LabelField>):LabelDraft {
  return Object.fromEntries(LABEL_FIELDS.map(field=>[field,edited.has(field)?draft[field]:label[field]??""])) as LabelDraft;
}
function parseLabel(body:unknown):SessionMetadataLabel {
  if (!body || typeof body!=="object" || !("label" in body) || !body.label || typeof body.label!=="object" || Array.isArray(body.label)) throw Error("invalid label");
  const label=body.label as Record<string,unknown>;
  for(const f of LABEL_FIELDS) if(f in label && typeof label[f]!=="string") throw Error("invalid label field");
  return label as SessionMetadataLabel;
}

export function SessionMetadata(target:SessionMetadataProps):React.ReactElement {
  return <SessionMetadataEditor key={JSON.stringify([target.hostId,target.harness,target.sessionId])} {...target}/>;
}
function SessionMetadataEditor({sessionId,harness,hostId,verified,renameVerified}:SessionMetadataProps):React.ReactElement {
  const [draft,setDraft]=React.useState<LabelDraft>(EMPTY_LABEL);
  const [saved,setSaved]=React.useState<SessionMetadataLabel|null>(null);
  const [saving,setSaving]=React.useState(false);
  const [message,setMessage]=React.useState<string|null>(null);
  const [failed,setFailed]=React.useState(false);
  const dirty=React.useRef(new Map<LabelField,number>());
  const sequence=React.useRef(0);
  const load=React.useRef<AbortController|null>(null);
  const pending=React.useRef<AbortController|null>(null);
  React.useEffect(()=>{
    setSaved(null);
    if(!verified){setSaving(false);setFailed(true);setMessage("Владелец сессии не подтверждён. Сохранённый черновик не проверен.");return;}
    const controller=new AbortController();load.current=controller;
    (async()=>{
      try{
        const response=await fetch(sessionLabelPath({sessionId,harness,hostId}),{headers:{accept:"application/json"},cache:"no-store",signal:controller.signal});
        if(!response.ok)throw Error("label unavailable");
        const label=parseLabel(await response.json());
        if(controller.signal.aborted)return;
        setSaved(label);setDraft(current=>mergeLoadedLabel(current,label,new Set(dirty.current.keys())));
        setFailed(false);setMessage(null);
      }catch{
        if(!controller.signal.aborted){setFailed(true);setMessage("Метаданные сессии недоступны.")}
      }
    })();
    return ()=>{controller.abort();pending.current?.abort();pending.current=null};
  },[sessionId,harness,hostId,verified]);
  const edit=(field:LabelField,value:string)=>{
    dirty.current.set(field,++sequence.current);
    setDraft(current=>({...current,[field]:value}));
  };
  const save=async()=>{
    if(pending.current || !verified || !hostId || !dirty.current.size)return;
    load.current?.abort();
    const controller=new AbortController();pending.current=controller;
    const versions=new Map(dirty.current);
    const patch=Object.fromEntries([...versions.keys()].map(field=>[field,draft[field]]));
    setSaving(true);setMessage(null);
    try{
      const response=await fetch("/api/sessions/label",{method:"POST",headers:{"content-type":"application/json",accept:"application/json"},signal:controller.signal,body:JSON.stringify({sessionId,harness,hostId,...patch})});
      const data=await response.json().catch(()=>({})) as SessionLabelSaveAnswer;
      if(controller.signal.aborted)return;
      const outcome=sessionLabelSaveOutcome(data,response.status);
      setFailed(outcome.failed);setMessage(outcome.message);
      if(!outcome.failed){
        const label=parseLabel(data);setSaved(label);
        for(const [field,revision] of versions)if(dirty.current.get(field)===revision)dirty.current.delete(field);
        setDraft(current=>mergeLoadedLabel(current,label,new Set(dirty.current.keys())));
      }
    }catch{
      if(!controller.signal.aborted){setFailed(true);setMessage("Не удалось сохранить метку сессии.")}
    }finally{
      if(!controller.signal.aborted){pending.current=null;setSaving(false)}
    }
  };
  return <div className="settings-block session-metadata" aria-label="Проект, цель и этап">
    <span className="eyebrow">ПРОЕКТ · ЦЕЛЬ · ЭТАП</span>
    <small className="settings-hint">Метки сохраняются в BezHarness отдельно от нативного имени сессии.</small>
    {LABEL_FIELDS.map((field,index)=><label key={field} className="herder-settings-field">
      {["Проект","Цель","Этап"][index]}
      <input className="herder-settings-input" value={draft[field]} onChange={event=>edit(field,event.target.value)} placeholder={["проект","цель","этап"][index]} />
    </label>)}
    <div className="inspector-actions"><button type="button" className="quiet-button" disabled={saving||!verified||!hostId||!dirty.current.size} onClick={()=>void save()}>{saving?"Сохраняю…":"Сохранить"}</button></div>
    {message && <SessionLabelNotice message={message} failed={failed}/>}
    <StartedByChoice target={{sessionId,harness,hostId}} verified={verified} stored={(saved as {startedBy?:string}|null)?.startedBy}/>
    <NativeLabelRename key={JSON.stringify([hostId,harness,sessionId,renameVerified])} target={{hostId,harness,sessionId}} verified={renameVerified===true} label={saved}/>
  </div>;
}

type RenameTarget=Omit<SessionMetadataProps,"verified"|"renameVerified">;
/** The owner's choice «моя / не моя» on a session; it wins over herder's guess of who started it. */
function StartedByChoice({target,verified,stored}:{target:RenameTarget;verified:boolean;stored?:string}){
  const [choice,setChoice]=React.useState(stored??"");
  const [busy,setBusy]=React.useState(false);
  React.useEffect(()=>setChoice(stored??""),[stored]);
  const set=async(value:string)=>{
    if(busy||!verified)return;
    setBusy(true);
    try{
      const response=await fetch("/api/sessions/label",{method:"POST",headers:{"content-type":"application/json",accept:"application/json"},body:JSON.stringify({...target,startedBy:value})});
      if(response.ok)setChoice(value);
    }finally{setBusy(false)}
  };
  const button=(value:string,text:string)=><button type="button" className="quiet-button" aria-pressed={choice===value} disabled={busy||!verified} onClick={()=>void set(choice===value?"":value)}>{text}</button>;
  return <div className="inspector-actions" aria-label="Чья сессия">{button("owner","Моя")}{button("agent","Не моя")}</div>;
}
export function nativeLabelTitle(label:SessionMetadataLabel):string{
  return LABEL_FIELDS.map(field=>label[field]?.trim()).filter(Boolean).join(" · ");
}
function validNativeTitle(title:unknown):title is string{
  return typeof title==="string"&&Boolean(title)&&title.trim()===title&&new TextEncoder().encode(title).length<=512&&!/[\x00-\x1f\x7f-\x9f]/u.test(title);
}
function nativeRenamePath(target:RenameTarget):string{
  return `/api/sessions/${encodeURIComponent(target.harness)}/${encodeURIComponent(target.sessionId)}/rename`;
}
function matchingRenameTarget(raw:unknown,target:RenameTarget):boolean{
  if(!raw||typeof raw!=="object"||Array.isArray(raw))return false;
  const t=(raw as {target?:RenameTarget}).target;
  return t?.hostId===target.hostId&&t?.harness===target.harness&&t?.sessionId===target.sessionId;
}
function NativeLabelRename({target,verified,label}:{target:RenameTarget;verified:boolean;label:SessionMetadataLabel|null}){
  const [state,setState]=React.useState<"idle"|"loading"|"ready"|"sending"|"confirmed"|"not_attempted"|"unknown"|"unsupported">("idle");
  const [current,setCurrent]=React.useState("");
  const [proposed,setProposed]=React.useState("");
  const [priorUnknown,setPriorUnknown]=React.useState(false);
  const [message,setMessage]=React.useState("");
  const pending=React.useRef<AbortController|null>(null);
  React.useEffect(()=>()=>pending.current?.abort(),[]);
  const prepare=async()=>{
    if(!verified||!label||!nativeLabelTitle(label)||pending.current)return;
    const c=new AbortController();pending.current=c;setState("loading");setMessage("");
    try{
      const response=await fetch(nativeRenamePath(target)+"?"+new URLSearchParams({hostId:target.hostId}),{cache:"no-store",signal:c.signal});
      const value=await response.json();
      if(c.signal.aborted)return;
      if(response.ok&&matchingRenameTarget(value,target)&&value.state==="available"&&validNativeTitle(value.title)&&(value.priorUnknown===undefined||typeof value.priorUnknown==="boolean")){
        if(value.priorUnknown===true)setPriorUnknown(true);
        setCurrent(value.title);setProposed(nativeLabelTitle(label));setState("ready");
      }else if(response.ok&&matchingRenameTarget(value,target)&&value.state==="unknown"){
        setPriorUnknown(true);setState("unknown");setMessage("Исход предыдущего переименования неизвестен. Автоматического повтора не будет.");
      }else{setState("unsupported");setMessage("Нативное переименование недоступно или текущий заголовок не подтверждён.");}
    }catch{if(!c.signal.aborted){setState("unsupported");setMessage("Нативное имя не прочитано.");}}
    finally{if(pending.current===c)pending.current=null;}
  };
  const rename=async()=>{
    if(!verified||pending.current||state!=="ready"||!validNativeTitle(proposed)||proposed===current)return;
    const operationId=crypto.randomUUID(),title=proposed,expectedPriorTitle=current;
    const c=new AbortController();pending.current=c;setState("sending");setMessage("");
    try{
      const response=await fetch(nativeRenamePath(target),{method:"POST",headers:{"Content-Type":"application/json"},signal:c.signal,body:JSON.stringify({hostId:target.hostId,operationId,title,expectedPriorTitle,priorUnknownAcknowledged:priorUnknown})});
      const value=await response.json();
      if(c.signal.aborted)return;
      if(response.ok&&matchingRenameTarget(value,target)&&value.operationId===operationId&&value.state==="confirmed"&&value.title===title&&value.previousTitle===expectedPriorTitle){
        setState("confirmed");setCurrent(title);setMessage(`Нативное имя подтверждено: «${title}»`);
      }else if(response.ok&&matchingRenameTarget(value,target)&&value.operationId===operationId&&value.state==="not_attempted"){
        setState("not_attempted");setMessage("Переименование не выполнялось. Получите текущее имя перед новой попыткой.");
      }else{setPriorUnknown(true);setState("unknown");setMessage("Исход переименования неизвестен. Автоматического повтора не будет.");}
    }catch{if(!c.signal.aborted){setPriorUnknown(true);setState("unknown");setMessage("Исход переименования неизвестен. Автоматического повтора не будет.");}}
    finally{if(pending.current===c)pending.current=null;}
  };
  return <section aria-label="Нативное имя сессии" className="settings-block">
    <small className="settings-hint">Отдельное явное переименование из сохранённых меток; обычное сохранение метки имя не меняет.</small>
    {state!=="ready"&&state!=="sending"&&<button type="button" className="quiet-button" disabled={!verified||!label||!nativeLabelTitle(label)||state==="loading"} onClick={()=>void prepare()}>Подготовить переименование</button>}
    {(state==="ready"||state==="sending")&&<>
      <p>Текущее нативное имя: <strong>{current}</strong></p>
      <label className="herder-settings-field">Новое нативное имя<input className="herder-settings-input" value={proposed} disabled={state==="sending"} onChange={e=>setProposed(e.target.value)}/></label>
      <button type="button" className="quiet-button" disabled={state!=="ready"||!validNativeTitle(proposed)||proposed===current} onClick={()=>void rename()}>Переименовать сессию</button>
    </>}
    {priorUnknown&&<p role="status">Предыдущий исход неизвестен: поздний результат старой операции может пересечься с новым переименованием. Можно проверить и изменить имя в нативном окне. Новая операция — только после чтения текущего имени и отдельного подтверждения.</p>}
    {message&&<small role="status">{message}</small>}
  </section>;
}

// --- Защита страницы сессии от сбоев отрисовки -------------------------------
/** Ключ, под которым панель помнит последнюю открытую сессию. */
export const ACTIVE_SESSION_STORAGE_KEY = "agent-herder.active-session";

/**
 * Модель с маршрутом подключения (`источник/модель`). Среда может прислать
 * `null` вместо строки (так делает ChatGPT), и `.includes` на нём роняет страницу.
 */
export const hasModelSource = (model: unknown): model is string => typeof model === "string" && model.includes("/");

/** Короткое описание сбоя для экрана восстановления: текст ошибки без стека. */
export function describeCrash(error: unknown): string {
  if (error instanceof Error) return error.message.trim() || error.name;
  if (typeof error === "string") return error.trim() || "Неизвестная ошибка";
  return "Неизвестная ошибка";
}

type CrashScreenProps = { message: string; onHome: () => void; onReload: () => void };

/** Экран вместо белой страницы: что сломалось и как выйти. */
export function CrashScreen({ message, onHome, onReload }: CrashScreenProps) {
  return <main className="app-crash" role="alert">
    <h1>Страница не смогла отрисоваться</h1>
    <p>Скорее всего, сломалась открытая сессия. Можно вернуться к списку сессий, панель забудет эту сессию.</p>
    <pre className="app-crash-message">{message}</pre>
    <div className="app-crash-actions">
      <button className="quiet-button" onClick={onHome}>К списку сессий</button>
      <button className="quiet-button" onClick={onReload}>Перезагрузить</button>
    </div>
  </main>;
}

/** Адрес списка сессий после сбоя: без раздела (`page`) и ссылки на сессию, прочие параметры остаются. */
export function crashRecoveryUrl(href: string): string {
  const url = new URL(href);
  url.searchParams.delete("page");
  url.hash = "";
  return url.toString();
}

/** Эффект на краю: забыть открытую сессию, закрыть панель сессии и открыть список. */
function leaveCrashedSession() {
  try {
    localStorage.removeItem(ACTIVE_SESSION_STORAGE_KEY);
    writePanelLayout({ ...readPanelLayout(), inspectorOpen: false });
  } catch { /* хранилище недоступно */ }
  window.history.replaceState(null, "", crashRecoveryUrl(window.location.href));
  window.location.reload();
}

/** hostId сессии из ответа деталей; ответ без session не должен ронять страницу. */
export const detailsHostId = (details: { session?: { hostId?: string } | null } | null | undefined): string | undefined =>
  details?.session?.hostId;

type ListApplied = { hostId?: string; cwd?: string; project?: string; harness?: string };

/** Фильтры списка после ответа сервера. Ответ запасного /api/sessions не несёт `applied`: тогда оставляем текущие. */
export function nextListSettings<S extends ListApplied>(current: S, answer: { warming?: boolean; applied?: ListApplied | null }): S {
  const applied = answer.applied;
  if (answer.warming || !applied) return current;
  if (current.hostId === applied.hostId && current.cwd === applied.cwd && current.project === applied.project && current.harness === applied.harness) return current;
  return { ...current, hostId: applied.hostId, cwd: applied.cwd, project: applied.project, harness: applied.harness };
}

type BoundaryState = { error: unknown; failed: boolean };

/** Ловит ошибку отрисовки, чтобы одна сломанная сессия не давала белый экран. */
export class AppErrorBoundary extends React.Component<{ children: React.ReactNode }, BoundaryState> {
  state: BoundaryState = { error: undefined, failed: false };
  static getDerivedStateFromError(error: unknown): BoundaryState {
    return { error, failed: true };
  }
  componentDidCatch(error: unknown, info: React.ErrorInfo) {
    console.error("BezHarness UI crashed", error, info.componentStack);
  }
  render() {
    if (!this.state.failed) return this.props.children;
    return <CrashScreen message={describeCrash(this.state.error)} onHome={leaveCrashedSession} onReload={() => window.location.reload()} />;
  }
}

/**
 * «Начато, но не закончено»: незакрытые цели и дела всех харнессов одним списком.
 * Экран только читает. Возобновить сессию отсюда нельзя: старый контекст устарел,
 * и продолжение впустую тратит токены.
 */

export type UnfinishedState = "active" | "paused" | "blocked" | "limited" | "stopped" | "open_items";

export type UnfinishedItem = {
  harness: string;
  id: string;
  title: string;
  goal: string | null;
  state: UnfinishedState;
  cwd: string | null;
  project: string | null;
  movedAtMs: number;
  remaining: string[];
  openCount: number;
  doneCount: number;
};

export type UnfinishedAnswer = {
  items: UnfinishedItem[];
  degraded: Array<{ harness: string; error: string; lastReadAtMs: number | null }>;
  readAtMs: number;
};

export type UnfinishedFilter = { harness: string; project: string };

export const NO_PROJECT = "Без проекта";
const PAGE_SIZE = 50;

const STATE_LABELS: Record<UnfinishedState, string> = {
  active: "Цель открыта",
  paused: "На паузе",
  blocked: "Заблокирована",
  limited: "Кончился лимит",
  stopped: "Остановилась",
  open_items: "Есть открытые дела",
};

/** Новое состояние с сервера не ломает строку. */
export const stateLabel = (state: string): string => STATE_LABELS[state as UnfinishedState] ?? "Не закончена";

const projectOf = (item: UnfinishedItem): string => item.project ?? NO_PROJECT;

export function filterItems(items: readonly UnfinishedItem[], filter: UnfinishedFilter): UnfinishedItem[] {
  return items.filter((item) => (!filter.harness || item.harness === filter.harness) && (!filter.project || projectOf(item) === filter.project));
}

/** Значения с их числом, самые частые первыми. */
export function countBy(items: readonly UnfinishedItem[], key: "harness" | "project"): Array<{ value: string; count: number }> {
  const counts = new Map<string, number>();
  for (const item of items) {
    const value = key === "project" ? projectOf(item) : item.harness;
    counts.set(value, (counts.get(value) ?? 0) + 1);
  }
  return [...counts].map(([value, count]) => ({ value, count })).sort((a, b) => b.count - a.count || a.value.localeCompare(b.value));
}

/** «Осталось 7, сделано 3»; у цели без списка дел счёта нет. */
export function progressText(item: Pick<UnfinishedItem, "openCount" | "doneCount">): string {
  if (item.openCount + item.doneCount === 0) return "";
  return `Осталось ${item.openCount}, сделано ${item.doneCount}`;
}

export function degradedText(entry: UnfinishedAnswer["degraded"][number]): string {
  const name = harnessLabel(entry.harness);
  if (entry.lastReadAtMs === null) return `${name}: сейчас не прочитать, этих данных в списке нет.`;
  return `${name}: сейчас не прочитать, показано последнее прочитанное (${new Date(entry.lastReadAtMs).toLocaleString("ru-RU")}).`;
}

/** Ссылка на переписку в этом же интерфейсе. */
export const sessionHref = (item: Pick<UnfinishedItem, "harness" | "id">): string => `/#/session/${encodeURIComponent(`${item.harness}:${item.id}`)}`;

export async function readUnfinished(request: typeof fetch = fetch): Promise<UnfinishedAnswer> {
  const response = await request("/api/unfinished", { credentials: "same-origin", cache: "no-store", headers: { accept: "application/json" } });
  if (!response.ok) throw new Error(`unfinished_${response.status}`);
  return await response.json() as UnfinishedAnswer;
}

function Row({ item }: { item: UnfinishedItem }) {
  const progress = progressText(item);
  const moved = new Date(item.movedAtMs);
  const hidden = item.openCount - item.remaining.length;
  return <li className="unfinished-row">
    <div className="unfinished-row-head">
      {item.harness === "openchamber" ? <span>{item.title}</span> : <a href={sessionHref(item)}>{item.goal ?? item.title}</a>}
      <time dateTime={moved.toISOString()} title={moved.toLocaleString("ru-RU")}>{relativeTimeRu(moved.toISOString())}</time>
    </div>
    <p className="unfinished-row-meta">
      <span className={`unfinished-state unfinished-state-${item.state}`}>{stateLabel(item.state)}</span>
      <span>{harnessLabel(item.harness)}</span>
      <span title={item.cwd ?? undefined}>{projectOf(item)}</span>
      {progress && <span>{progress}</span>}
    </p>
    {item.remaining.length > 0 && <ul className="unfinished-items">
      {item.remaining.map((text, index) => <li key={index}>{text}</li>)}
      {hidden > 0 && <li className="unfinished-more">и ещё {hidden}</li>}
    </ul>}
  </li>;
}

export function UnfinishedList({ answer, filter, onFilter, limit, onMore }: {
  answer: UnfinishedAnswer; filter: UnfinishedFilter; onFilter: (filter: UnfinishedFilter) => void; limit: number; onMore: () => void;
}) {
  const shown = filterItems(answer.items, filter);
  const harnesses = countBy(answer.items, "harness");
  const projects = countBy(filterItems(answer.items, { ...filter, project: "" }), "project");
  return <>
    {answer.degraded.length > 0 && <div className="unfinished-degraded" role="status">{answer.degraded.map((entry) => <p key={entry.harness}>{degradedText(entry)}</p>)}</div>}
    <div className="unfinished-filters">
      <div className="unfinished-harnesses" role="group" aria-label="Харнесс">
        <button type="button" aria-pressed={!filter.harness} onClick={() => onFilter({ harness: "", project: "" })}>Все <small>{answer.items.length}</small></button>
        {harnesses.map(({ value, count }) => <button type="button" key={value} aria-pressed={filter.harness === value} onClick={() => onFilter({ harness: value, project: "" })}>{harnessLabel(value)} <small>{count}</small></button>)}
      </div>
      <label>Проект <select value={filter.project} onChange={(event) => onFilter({ ...filter, project: event.target.value })}>
        <option value="">Все проекты</option>
        {projects.map(({ value, count }) => <option key={value} value={value}>{value} ({count})</option>)}
      </select></label>
    </div>
    {shown.length === 0
      ? <p className="unfinished-empty">{answer.degraded.length > 0 ? "В прочитанных данных незаконченной работы не нашлось." : "Незаконченной работы не нашлось."}</p>
      : <ul className="unfinished-list">{shown.slice(0, limit).map((item) => <Row key={`${item.harness}:${item.id}`} item={item} />)}</ul>}
    {shown.length > limit && <button type="button" className="unfinished-next" onClick={onMore}>Показать ещё {Math.min(PAGE_SIZE, shown.length - limit)} из {shown.length - limit}</button>}
  </>;
}

/** Читается, только когда его развернули: сервер обходит хранилища всех харнессов. */
export function UnfinishedWork(): React.ReactElement {
  const [answer, setAnswer] = React.useState<UnfinishedAnswer>();
  const [failed, setFailed] = React.useState(false);
  const [open, setOpen] = React.useState(false);
  const [filter, setFilter] = React.useState<UnfinishedFilter>({ harness: "", project: "" });
  const [limit, setLimit] = React.useState(PAGE_SIZE);
  const load = React.useCallback(() => {
    setFailed(false);
    readUnfinished().then(setAnswer, () => setFailed(true));
  }, []);
  React.useEffect(() => { if (open) load(); }, [open, load]);
  return <details className="unfinished-work" onToggle={(event) => setOpen(event.currentTarget.open)}>
    <summary>Начатые и брошенные сессии</summary>
    <p className="unfinished-lead">Цели и дела, которые остались открытыми. Сессии, которые работают сейчас, сюда не входят.</p>
    {failed && <p role="alert" className="unfinished-error">Список не загрузился. <button type="button" onClick={load}>Повторить</button></p>}
    {!answer && !failed && <p role="status">Собираю список…</p>}
    {answer && <UnfinishedList answer={answer} filter={filter} limit={limit} onMore={() => setLimit((value) => value + PAGE_SIZE)} onFilter={(next) => { setFilter(next); setLimit(PAGE_SIZE); }} />}
  </details>;
}

/**
 * Общий список дел: та же доска, что `progress_show` открывает в чате (MCP Apps). Здесь
 * пастух сам играет роль чата: отвечает доске, ходит за неё на сервер и даёт ей свои цвета.
 */
type Params = Record<string, unknown>;
export type BoardMessage = { jsonrpc?: unknown; id?: number; method?: unknown; params?: Params };
/** Что делать с сообщением доски. */
export type BoardStep =
  | { kind: "reply"; id: number; result: unknown }
  | { kind: "refuse"; id: number; message: string }
  | { kind: "call"; id: number; url: string; init: RequestInit }
  | { kind: "open"; id: number; url: string }
  | { kind: "height"; height: number }
  | { kind: "plan"; topic: string; view: string; waits: boolean }
  | { kind: "filters"; hidden: string[] }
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

/** Only the board's unfiltered task read can replace the last list. */
export function isBoardTaskRead({params}: BoardMessage): boolean {
  const args = boardObject(params?.arguments);
  return params?.name === "goal_list" && args.brief === false &&
    Object.keys(args).every(key => ["brief", "recentGoals", "waitQuestions", "waitResources"].includes(key));
}

export function boardStep(message: BoardMessage, context: ReturnType<typeof boardContext>): BoardStep {
  if (message?.jsonrpc !== "2.0") return { kind: "none" };
  const { id, method, params = {} } = message;
  if (method === "ui/notifications/size-changed") {
    const height = Number(params.height);
    return Number.isFinite(height) && height > 0 ? { kind: "height", height: Math.ceil(height) } : { kind: "none" };
  }
  if (method === "herder/plan") return { kind: "plan", topic: String(params.topic ?? ""), view: String(params.view ?? ""), waits: params.waits === true };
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
const cachedBoardPage=page.replace('const HEARD = {',`const HEARD = {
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

export function ProgressScreen({cache,scope}:{cache?:SessionViewCache;scope?:string}={}): React.ReactElement {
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
      const message = event.data as BoardMessage;
      const step = boardStep(message, readContext());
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
      const primary = isBoardTaskRead(message);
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
    if (frame.current) frame.current.srcdoc = cachedBoardPage.replace("</head>", `<style>${sharedTokens}\n${sharedDesign}</style></head>`) + activityPart + waitsPart;
    return () => { controller.abort(); window.removeEventListener("message", hear); repaint.disconnect(); };
  }, []);
  return <div className="progress-page">
    {copyTime!==undefined&&<p className="cached-view-notice" role="status">{storedCopyLabel(copyTime)}</p>}
    <iframe ref={frame} title="Общий список дел" sandbox="allow-scripts" style={{ height, colorScheme: theme === "light" ? "light" : "dark" }} />
    <UnfinishedWork />
  </div>;
}


/** Events may arrive faster than a native history read. Keep that read current until it settles; only explicit
 * reloads or session changes supersede it. An event during the read asks for one more read; a timer poll does not. */
export class DetailsReadGate {
  private revision = 0;
  private pending?: { key: string; revision: number; again: boolean; adoptPrefix?:(scope:string)=>void };
  private knownScope = false;
  private adoptedScope?: { key:string; selection:number };
  adoptInitialScope(scope:string,key:string|undefined,selection:number,exactLocal:boolean):boolean {
    const first=Boolean(scope)&&!this.knownScope;
    this.knownScope ||= Boolean(scope);
    if(!first||!key||!exactLocal)return false;
    this.adoptedScope={key,selection};
    if(this.pending?.key===key)this.pending.adoptPrefix?.(scope);
    return true;
  }
  onInitialScope(revision:number,read:(scope:string)=>void):void {
    if(this.pending?.revision===revision)this.pending.adoptPrefix=read;
  }
  consumeScopeAdoption(key:string|undefined,selection:number):boolean {
    const adopted=this.adoptedScope;this.adoptedScope=undefined;
    return Boolean(adopted&&adopted.key===key&&adopted.selection===selection);
  }
  begin(key: string, explicit: boolean, poll = false): number | undefined {
    if (!explicit && this.pending?.key === key) { this.pending.again ||= !poll; return undefined; }
    const revision = ++this.revision;
    this.pending = { key, revision, again: false };
    return revision;
  }
  isCurrent(revision: number): boolean { return revision === this.revision; }
  /** True when the finished read may already be older than an event that came during it. */
  finish(revision: number): boolean {
    if (this.pending?.revision !== revision) return false;
    const { again } = this.pending;
    this.pending = undefined;
    return again;
  }
  invalidate(): void { ++this.revision; this.pending = undefined; this.adoptedScope=undefined; }
}


export type SessionDetails = { session: HerderSession; attachmentDelivery?: unknown; lineage?: { kind?: string; parentId?: string; role?: string; task?: string }; children?: HerderSession[]; messages: SessionMessageView[]; history?: { source: string; complete: boolean } };

/** The initial machine directory may adopt only a live exact local response, never an unknown or cached identity. */
export function canAdoptLocalDetailScope(details:SessionDetails|null,key:string|undefined,hostId:string,priorHostId:string,pin:{key:string;hostId?:string}|undefined,trusted:boolean):boolean {
  return Boolean(trusted&&key&&hostId&&(!priorHostId||priorHostId===hostId)&&details?.session&&!details.session.remote&&keyOf(details.session)===key&&details.session.hostId===hostId&&pin?.key===key&&pin.hostId===hostId);
}
export function sameLocalDetail(previous: SessionDetails | null | undefined, hostId: string | undefined, harness: string, id: string): previous is SessionDetails {
  return Boolean(hostId && previous?.session?.hostId === hostId && previous.session.harness === harness && previous.session.id === id && Array.isArray(previous.messages));
}

/** A quick tail updates existing ids and appends new ids without discarding the hydrated prefix. */
export function mergeLocalDetailTail(previous: SessionDetails | null | undefined, latest: SessionDetails): SessionDetails {
  if (!sameLocalDetail(previous, latest.session.hostId, latest.session.harness, latest.session.id)) return latest;
  const messages = new Map(previous.messages.map(message => [message.id, message]));
  for (const message of latest.messages) messages.set(message.id, message);
  return {...previous, ...latest, children: latest.children ?? previous.children, messages: [...messages.values()].slice(-50)};
}

export { cacheableChatPage };

export function cacheableLocalDetails(details:SessionDetails):SessionDetails {
 const {session,messages,history,children}=details;
 const {model,messageCount,durationSec,costUsd}=session;
 return {session:{...cacheableChatRow(session),model,messageCount,durationSec,costUsd},
  messages:cacheableMessages(messages),history:history&&{source:history.source,complete:history.complete},
  children:children?.map(cacheableChatRow)};
}

export async function readCachedLocalCopy(cache: SessionViewCache, scope: string, localHostId: string, hostId: string | undefined, harness: string, id: string): Promise<StoredCopy<SessionDetails> | undefined> {
  if (!scope || !hostId || hostId !== localHostId) return undefined;
  const row = await cache.get<SessionDetails>(scope, {hostId,harness,nativeSessionId:id});
  if (!row || !sameLocalDetail(row.value,hostId,harness,id)) return undefined;
  try { return {...row,value:{...row.value, messages: normalizeSessionMessages(row.value.messages)}}; } catch { return undefined; }
}

/** The optional cache never delays the authoritative server read. */
export function retainLocalDetailTail(cache: SessionViewCache, scope: string, localHostId: string, latest: SessionDetails, previous: Promise<SessionDetails | undefined>, isCurrent: () => boolean, mergeVisible: (prefix: SessionDetails) => void): void {
  const {hostId,harness,id:nativeSessionId}=latest.session;
  if (!scope || !hostId || hostId!==localHostId) return;
  void previous.then(prefix=>{
    if (!isCurrent()) return;
    if (prefix) mergeVisible(prefix);
    void cache.put(scope,{hostId,harness,nativeSessionId},cacheableLocalDetails(mergeLocalDetailTail(prefix,latest)));
  });
}
