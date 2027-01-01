import type { SessionMessagePart, SessionMessageView } from "../types/index.js";
import * as React from "react";
import { splitSystemBlocks } from './json-rendering.js';

export function chatParts(source: string) {
  const context = /^\s*<session-context(?:\s+[^>]*)?>[\s\S]*?<\/session-context>/i.exec(source);
  const {text, blocks} = splitSystemBlocks(source.slice(context?.[0].length ?? 0));
  if (context) blocks.unshift({label:'Контекст чата', body:context[0].trim()});
  const schema = /^Answer with ONLY one JSON object matching this schema: (\{.*\})$/m.exec(text);
  if (schema && schema.index + schema[0].length === text.length && text.slice(0,schema.index).split('```').length % 2) {
    try {
      JSON.parse(schema[1]!);
      return {text:text.slice(0,schema.index).trimEnd(), blocks:[...blocks,{label:'Формат ответа',body:schema[0]}]};
    } catch { /* Leave incomplete streamed text visible. */ }
  }
  return {text,blocks};
}

export function waitingQuestion(message?: SessionMessageView) {
  const text = message?.role === 'assistant' ? message.parts.filter(p=>p.type==='text').map(p=>p.text).join('\n') || message.text : '';
  const question = text && chatParts(text).text.split('\n').at(-1)?.trim();
  return question?.endsWith('?') && question.length <= 140 ? question : 'Ждёт вашего ответа';
}

export function activitySummary(parts: SessionMessagePart[], elapsedMs = 0) {
  const calls = parts.filter(p=>p.type==='tool_call').length;
  const count = calls || parts.filter(p=>p.type==='tool_result').length;
  if (!count) return 'Размышления';
  const last = count % 100 >= 11 && count % 100 <= 14 ? 0 : count % 10;
  const noun = last === 1 ? 'действие' : last >= 2 && last <= 4 ? 'действия' : 'действий';
  return `Сделал ${count} ${noun}` + (elapsedMs >= 60000 ? ` · ${Math.floor(elapsedMs/60000)} мин` : '');
}

export function ChatRead({failure, retry}: {failure?:string; retry:()=>void}) {
  const [slow,setSlow] = React.useState(false);
  const [attempt,restart] = React.useReducer(n=>n+1,0);
  React.useEffect(()=>{
    const timer = window.setTimeout(()=>setSlow(true),10000);
    return ()=>window.clearTimeout(timer);
  },[attempt]);
  return failure || slow ? <div className="chat-notice" role="status">
    {failure || 'Чат загружается дольше обычного.'} <button className="quiet-button" type="button" onClick={()=>{setSlow(false);restart();retry();}}>Повторить</button>
  </div> : <div className="chat-placeholder" role="status" aria-label="Открываю чат…"><span>Открываю чат…</span><i/><i/><i/><i/><i/></div>;
}


// Keep text and its attribution in place. Collect work at the first activity of its turn.
export function turnRows<T extends {message: SessionMessageView}>(rows: T[], grouped = true) {
  if (!grouped) return rows as (T & {elapsedMs?:number})[];
  const work = new Map<string, {parts:SessionMessagePart[]; index:number; end?:string}>();
  const prepared = rows.map(({message},index)=>{
    const {turnId,role,parts,timestamp} = message;
    if (!turnId || (role !== 'assistant' && role !== 'tool')) return;
    const segments = groupMessagePartSegments(parts);
    const activity = segments.flatMap(s=>s.kind==='activity' ? s.parts : []);
    const turn = work.get(turnId) ?? {parts:[] as SessionMessagePart[], index, end:timestamp};
    if (timestamp) turn.end = timestamp;
    if (!activity.length) return;
    turn.parts.push(...activity);
    work.set(turnId,turn);
    return {segments,turn};
  });
  const result: (T & {elapsedMs?:number})[] = [];
  rows.forEach((row,index)=>{
    const entry = prepared[index];
    if (!entry) { result.push(row); return; }
    const {turn,segments} = entry;
    const first = segments.find(s=>s.kind==='activity');
    const parts = segments.flatMap(s=>s.kind==='content' ? s.parts : s===first && turn.index===index ? turn.parts : []);
    if (!parts.length) return;
    const elapsedMs = Date.parse(turn.end ?? '') - Date.parse(row.message.timestamp ?? '');
    result.push({...row,message:{...row.message,parts},elapsedMs});
  });
  return result;
}

export type MessagePartSegment = { kind: "activity" | "content"; parts: SessionMessagePart[] };

function metadataAttachmentName(part: SessionMessagePart): string | undefined {
  const type = String(part.type); // Native file parts are metadata, not a new download surface.
  if (type !== "file" && type !== "image") return undefined;
  const name = part.fileName ?? part.name;
  return typeof name === "string" && name.trim() && name.length <= 255 ? name : undefined;
}

export function visibleMessageAttachment(part: SessionMessagePart): boolean {
  return (part.type === "image" && Boolean(part.imageUrl)) || Boolean(metadataAttachmentName(part));
}

export function MessageAttachment({ part }: { part: SessionMessagePart }) {
  if (part.type === "image" && part.imageUrl) return <a href={part.imageUrl} target="_blank" rel="noreferrer"><img className="message-image" src={part.imageUrl} alt={part.fileName || "Прикреплённое изображение"} /></a>;
  const name = metadataAttachmentName(part);
  return name ? <span className="message-attachment-name">📎 {name}</span> : null;
}

function toolLabel(part: SessionMessagePart): { label: string; commands: boolean } {
  const input = typeof part.input === "object" && part.input !== null ? part.input as Record<string, unknown> : undefined;
  const name = part.name || "";
  if (name === "subagent") {
    const agent = typeof input?.agentPath === "string" ? ` ${input.agentPath}` : "";
    const completed = input?.kind === "completed" || input?.kind === "finished";
    return { label: `Субагент${agent}${completed ? " завершил работу" : input?.kind === "spawned" ? " запущен" : ""}`, commands: false };
  }
  // Read wrapper source as data only. Never execute it or evaluate arguments.
  const code = name === "exec" || name === "functions.exec"
    ? typeof part.input === "string" ? part.input : typeof input?.code === "string" ? input.code : ""
    : "";
  const wrapped = code ? Array.from(code.matchAll(/\btools(?:\.([A-Za-z_$][\w$]*)|\[\s*["']([\w.:-]+)["']\s*\])\s*\(/g), match => match[1] || match[2]!) : [];
  if (wrapped.length) {
    const labels = wrapped.map(tool => toolLabel({ type: "tool_call", name: tool }));
    return labels.every(label => label.commands) ? { label: "Выполнил команды", commands: true }
      : { label: [...new Set(labels.map(label => label.label))].join(" · "), commands: false };
  }
  const short = name.replace(/^functions\./, "");
  if (["command", "exec_command", "shell_exec", "bash", "terminal"].includes(short)) return { label: "Выполнил команды", commands: true };
  if (short === "view_image") return { label: "Просмотрено изображение", commands: false };
  if (["read_file", "read_text_file"].includes(short)) return { label: "Прочитан файл", commands: false };
  if (short === "apply_patch") return { label: "Внесены изменения", commands: false };
  if (short === "write_stdin") return { label: "Проверено выполнение команды", commands: false };
  const mcp = name.match(/^(?:mcp__)?(.+?)__(?:.+)$/) || name.match(/^([^/]+)\/(.+)$/);
  if (mcp) {
    const aliases: Record<string, string> = { agent_herder: "BezHarness", context_mode: "Context Mode", UserIO: "UserIO", userio: "UserIO", gptadmin: "BezHands", noticeplace: "Notice Place", AskSecret: "AskSecret", xerj: "XERJ", grepmesh: "GrepMesh" };
    const integration = aliases[mcp[1]!.replace(/-/g, "_")] || mcp[1]!.replace(/^(?:codex_apps__)/, "").replace(/[_-]+/g, " ");
    return { label: `Использовано ${integration}`, commands: false };
  }
  return { label: name === "exec" || name === "functions.exec" ? "Выполнен сценарий" : "Использован инструмент", commands: false };
}

type ToolEntry = { part: SessionMessagePart; result?: SessionMessagePart };

function ActivityIcon({ label }: { label: string }) {
  const kind = label.includes("команд") || label === "Выполнен сценарий" ? "terminal"
    : label === "Просмотрено изображение" ? "image" : "integration";
  return <svg className="activity-semantic-icon" data-activity-icon={kind} aria-hidden="true" viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" strokeLinejoin="round">
    {kind === "terminal" ? <><rect x="2" y="3" width="16" height="14" rx="2" /><path d="m5 7 3 3-3 3m5 0h4" /></>
      : kind === "image" ? <><rect x="2" y="3" width="16" height="14" rx="2" /><circle cx="6.5" cy="7.5" r="1.5" /><path d="m3 15 4-4 3 3 3-5 4 6" /></>
        : <><path d="M7 2v4m6-4v4M5 6h10v3a5 5 0 0 1-10 0V6Zm5 8v4" /></>}
  </svg>;
}

export function ToolDetails({ entries, label, initiallyOpen = false }: { entries: ToolEntry[]; label: string; initiallyOpen?: boolean }) {
  const [open, setOpen] = React.useState(initiallyOpen);
  const failed = entries.some(({ part, result }) => part.error || result?.error);
  return <details open={open} className={`tool-actions tool-action-row${failed ? " tool-actions-failed" : ""}`} onToggle={event => setOpen(event.currentTarget.open)}>
    <summary><ActivityIcon label={label} /><span className="tool-action-name">{label}</span></summary>
    {open && <div className="tool-actions-body">
      {entries.map(({ part, result }, index) => <div className="tool-actions-item" key={index}>
        <b>{part.name || "Инструмент"} · {part.error || result?.error ? "Ошибка" : part.name === "subagent" ? "Взаимодействие" : result || part.type === "tool_result" ? "Готово" : "Вызов"}</b>
        {part.type === "tool_call" && part.input !== undefined && <><b>Вход</b><pre>{typeof part.input === "string" ? part.input : JSON.stringify(part.input, null, 2)}</pre></>}
        {(result?.output ?? part.output) !== undefined && <><b>Результат</b><pre>{result?.output ?? part.output}</pre></>}
      </div>)}
    </div>}
  </details>;
}

export function groupMessagePartSegments(parts: SessionMessagePart[]): MessagePartSegment[] {
  const segments: MessagePartSegment[] = [];
  for (const part of parts) {
    const kind = part.type === "thinking" || part.type === "tool_call" || part.type === "tool_result" ? "activity" : "content";
    const previous = segments[segments.length - 1];
    if (previous?.kind === kind) previous.parts.push(part);
    else segments.push({ kind, parts: [part] });
  }
  return segments;
}

export function MessageActivityRows({ parts, showReasoning, showTools }: {
  parts: SessionMessagePart[];
  showReasoning: boolean;
  showTools: boolean;
}) {
  const rows: React.ReactNode[] = [];
  let commands: ToolEntry[] = [];
  const flushCommands = () => {
    if (!commands.length) return;
    rows.push(<ToolDetails key={`commands:${rows.length}`} entries={commands} label="Выполнил команды" />);
    commands = [];
  };
  for (let index = 0; index < parts.length; index += 1) {
    const part = parts[index]!;
    if (part.type === "thinking") {
      if (!part.text?.trim() && index !== parts.length - 1) continue;
      flushCommands();
      if (!showReasoning) continue;
      rows.push(<details className="oc-disclosure activity-thinking" key={`thinking:${index}`}>
        <summary>Думаю</summary>
        {part.text?.trim() ? <pre>{part.text}</pre> : <p className="activity-empty-summary">Codex не сохранил публичную сводку этого события.</p>}
      </details>);
      continue;
    }
    if (part.type !== "tool_call" && part.type !== "tool_result") { flushCommands(); continue; }
    if (!showTools) continue;
    const isCall = part.type === "tool_call";
    const next = parts[index + 1];
    const result = isCall && part.name && part.name !== "subagent" && next?.type === "tool_result" && next.name === part.name ? next : undefined;
    if (result) index += 1;
    const label = toolLabel(part);
    if (label.commands) commands.push({ part, result });
    else {
      flushCommands();
      rows.push(<ToolDetails key={`tool:${index}`} entries={[{ part, result }]} label={label.label} />);
    }
  }
  flushCommands();
  return <div className="message-activity-rows">
    {rows}
  </div>;
}

/** Details and integrator history render through different components. Prefer
 * native message identity, then timestamp/role if the two readers use different IDs. */
export function readingMarker(message:Pick<SessionMessageView,'id'|'nativeMessageId'|'timestamp'|'role'>){
 return { 'data-reading-id':message.nativeMessageId||message.id,
  'data-reading-time':message.timestamp?JSON.stringify([message.timestamp,message.role]):undefined };
}

export function useReadingAnchor(scroll:React.RefObject<HTMLDivElement|null>,target:string|undefined,revision:unknown){
 const saved=React.useRef<{target:string|undefined;id?:string;time?:string;offset:number;top:number}>(undefined);
 const capture=()=>{
  const box=scroll.current;if(!box)return;
  const edge=box.getBoundingClientRect().top;
  const row=Array.from(box.querySelectorAll<HTMLElement>('[data-reading-id]')).find(r=>r.getBoundingClientRect().bottom>edge);
  saved.current={target,id:row?.dataset.readingId,time:row?.dataset.readingTime,offset:row?row.getBoundingClientRect().top-edge:0,top:box.scrollTop};
 };
 React.useLayoutEffect(()=>{
  const box=scroll.current,point=saved.current;
  saved.current=undefined;
  if(!box||!point||point.target!==target)return;
  const rows=Array.from(box.querySelectorAll<HTMLElement>('[data-reading-id]'));
  const anchor=rows.find(row=>point.id&&row.dataset.readingId===point.id)
    ??rows.find(row=>point.time&&row.dataset.readingTime===point.time);
  if(anchor)box.scrollTop+=anchor.getBoundingClientRect().top-box.getBoundingClientRect().top-point.offset;
  else box.scrollTop=point.top;
 },[target,revision,scroll]);
 // A metadata-only commit can leave the visible transcript unchanged. Never reuse that snapshot on a later update.
 React.useLayoutEffect(()=>{saved.current=undefined;});
 return capture;
}
