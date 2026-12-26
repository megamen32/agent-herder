import * as React from 'react';
import {canDeleteOutboxEntry,isOutboxUnfinished,outboxStatusLabel,type OutboxEntry} from './composer-delivery.js';
import './composer-queue.css';

type Address = Pick<OutboxEntry, 'hostId'>;

export type DetailPin = {key:string; scope:unknown; hostId?:string};
export function pinnedHost(pin: DetailPin | undefined, key: string, scope: unknown, candidate?: string) {
  return pin?.key === key && pin.scope === scope ? pin.hostId ?? candidate : candidate;
}

export const draftKey = (sessionKey?: string, hostId?: string) => JSON.stringify([sessionKey, hostId]);

// Capture the address in the setter too: an upload may finish after a host switch.
export function useHostDraft<T>(sessionKey: string | undefined, hostId: string | undefined, initial: T) {
  const key = draftKey(sessionKey, hostId);
  const [values, setValues] = React.useState<Record<string,T>>({});
  const update = (value: React.SetStateAction<T>) => setValues(previous => ({
    ...previous, [key]: typeof value === 'function'
      ? (value as (prior:T)=>T)(previous[key] ?? initial) : value,
  }));
  return [values[key] ?? initial, update] as const;
}

export function continuationEntries(entries: OutboxEntry[], hostId?: string) {
  const uncertain = entries.filter(entry => !entry.hostId && entry.status !== 'ready' && isOutboxUnfinished(entry));
  return uncertain.concat(hostOutbox(entries, hostId));
}

export function UnaddressedQueue({entries, onReviewed, onCheck}: {entries: OutboxEntry[]; onReviewed: (id:string)=>void; onCheck:(entry:OutboxEntry)=>void}) {
  const legacy = entries.filter(entry => !entry.hostId && entry.status !== 'delivered');
  if (!legacy.length) return null;
  return <details className="composer-queue">
    <summary>Без подтверждённого адреса ({legacy.length})</summary>
    <p>Получатель неизвестен. Текст можно скопировать. Проверьте доставку перед повторной отправкой.</p>
    {legacy.map(entry => <section key={entry.inputId}>
      <small>{entry.sessionKey} · {outboxStatusLabel(entry.status)}</small>
      <pre>{entry.text}</pre>
      {entry.status !== 'ready' && <button type="button" onClick={()=>onCheck(entry)}>Проверить доставку</button>}
      <button type="button" onClick={() => {
        if (window.confirm(entry.status === 'ready' ? 'Удалить неотправленный черновик и его вложения из этого браузера?' : 'Вы проверили доставку? Запись будет удалена только из этого браузера. Это не отменит и не повторит отправку.')) onReviewed(entry.inputId);
      }}>{entry.status === 'ready' ? 'Удалить черновик' : 'Сверено — удалить локально'}</button>
      {entry.images?.map(image => <a key={image.id} download={image.fileName}
        href={`/api/session-${image.kind === 'file' ? 'files' : 'images'}/${encodeURIComponent(image.id)}`}>{image.fileName}</a>)}
    </section>)}
  </details>;
}

export function deliveryHost(saved?: Address, selected?: string, catalog?: string) {
  // A legacy entry has no proven recipient, even if the current selection matches its key.
  return saved ? saved.hostId : selected ?? catalog;
}

export function hostOutbox<T extends Address>(entries: readonly T[], hostId?: string): T[] {
  return hostId ? entries.filter(entry => entry.hostId === hostId) : [];
}

export const canEditQueuedEntry=(entry:OutboxEntry)=>entry.mode==='queue'&&(
  entry.status==='ready'||Boolean(entry.jobId)&&['deferred','pending'].includes(entry.status));

export function ComposerQueue({entries,busy,pending,canSteer,onSteer,onCancel,onEdit,onCheck,onRetry,onDismiss}:{
  entries:OutboxEntry[];busy:ReadonlySet<string>;pending:(id:string)=>boolean;canSteer:(entry:OutboxEntry)=>boolean;
  onSteer:(id:string)=>void;onCancel:(id:string)=>void;onEdit:(id:string)=>void;onCheck:(entry:OutboxEntry)=>void;onRetry:(id:string)=>void;onDismiss:(id:string)=>void;
}){
  const [expanded,setExpanded]=React.useState<Set<string>>(new Set());
  const toggle=(id:string)=>setExpanded(current=>{const next=new Set(current);next.has(id)?next.delete(id):next.add(id);return next;});
  return <div className="composer-queue" aria-label="Очередь сообщений">{entries.map(entry=><div className={`composer-queue-item queue-${entry.status}`} key={entry.inputId}>
    <div className="composer-queue-row">
      <button type="button" className="composer-queue-expand" aria-label={expanded.has(entry.inputId)?'Свернуть сообщение очереди':'Развернуть сообщение очереди'} aria-expanded={expanded.has(entry.inputId)} onClick={()=>toggle(entry.inputId)}>{expanded.has(entry.inputId)?'▾':'▸'}</button>
      <span className="composer-queue-icon" title={outboxStatusLabel(entry.status)} aria-label={outboxStatusLabel(entry.status)}>↳</span>
      <button type="button" className="composer-queue-preview" title={entry.text} onClick={()=>toggle(entry.inputId)}>{entry.text||'Прикреплённое изображение'}</button>
      {canSteer(entry)&&<button type="button" className="composer-queue-steer" disabled={busy.has(entry.inputId)} onClick={()=>onSteer(entry.inputId)} title="Отправить в текущий ход, не прерывая работу модели"><span aria-hidden="true">↪</span><span>Скорректировать</span></button>}
      {canEditQueuedEntry(entry)&&<button type="button" className="composer-queue-action" disabled={busy.has(entry.inputId)} aria-label="Редактировать сообщение очереди" title="Редактировать" onClick={()=>onEdit(entry.inputId)}><svg viewBox="0 0 20 20" aria-hidden="true"><path d="m4 13 8-8 3 3-8 8-4 1zM11 6l3 3"/></svg></button>}
      {canDeleteOutboxEntry(entry)&&<button type="button" className="composer-queue-action" disabled={busy.has(entry.inputId)} aria-label="Отменить сообщение очереди" title="Отменить" onClick={()=>onCancel(entry.inputId)}><svg viewBox="0 0 20 20" aria-hidden="true"><path d="M4 5h12M8 5V3h4v2M6 5l1 12h6l1-12M9 8v6M11 8v6"/></svg></button>}
      <button type="button" className="composer-queue-action" aria-label="Подробнее о сообщении очереди" aria-expanded={expanded.has(entry.inputId)} title="Подробнее" onClick={()=>toggle(entry.inputId)}>···</button>
    </div>
    {expanded.has(entry.inputId)&&<div className="composer-queue-details">
      <small>{outboxStatusLabel(entry.status)}</small><p>{entry.text}</p>
      {entry.images?.map(image=><img src={image.url} alt={image.fileName} key={image.id}/>)}
      {entry.error&&<p role="status">{entry.error}</p>}{entry.note&&<p>{entry.note}</p>}
      {entry.status==='unknown'&&<button type="button" onClick={()=>onCheck(entry)}>Проверить доставку</button>}
      {entry.status==='ready'&&<button type="button" disabled={pending(entry.inputId)} onClick={()=>onRetry(entry.inputId)}>Отправить</button>}
      {entry.status==='failed'&&entry.nonRetryable!==true&&<button type="button" onClick={()=>onRetry(entry.inputId)}>Повторить</button>}
      {['delivered','accepted','failed','unknown'].includes(entry.status)&&<button type="button" onClick={()=>onDismiss(entry.inputId)}>Убрать из списка</button>}
    </div>}
  </div>)}</div>;
}

/** Attachment delivery requires an explicit declaration from the resolved
 * session owner, not the first instance advertising this kind of harness. */
type Target = { hostId?: string; harness?: string; sessionId?: string };
export type AttachmentControls = { target?: Required<Target>; instanceRef?: string; sessionRef?: string; maxBytes?: number; maxFiles?: number; imageInput: boolean; fileInput: boolean };
const unavailable: AttachmentControls = { imageInput: false, fileInput: false };
export const attachmentUnavailable = "Передача вложений недоступна для выбранной сессии. Черновик сохранён.";

const exact = (value: unknown, target: Target): value is Required<Target> => {
  if (!value || typeof value !== "object" || !target.hostId || !target.harness || !target.sessionId) return false;
  const v = value as Target;
  return v.hostId === target.hostId && v.harness === target.harness && v.sessionId === target.sessionId;
};

export function attachmentControls(declaration: unknown, target: Target, verified: boolean): AttachmentControls {
  if (!verified || !declaration || typeof declaration !== "object") return unavailable;
  const d = declaration as {target?: unknown; instanceRef?: unknown; sessionRef?: unknown; maxBytes?: unknown; maxFiles?: unknown; available?: unknown; imageInput?: unknown; fileInput?: unknown};
  if (d.available !== true || !exact(d.target, target) || typeof d.instanceRef !== "string" || !d.instanceRef.trim() || typeof d.sessionRef !== "string" || !d.sessionRef.trim() || !positiveInteger(d.maxBytes) || !positiveInteger(d.maxFiles)) return unavailable;
  return { target: d.target, instanceRef:d.instanceRef, sessionRef:d.sessionRef, maxBytes:d.maxBytes, maxFiles:d.maxFiles, imageInput: d.imageInput === true, fileInput: d.fileInput === true };
}

const positiveInteger=(value:unknown):value is number=>typeof value==="number" && Number.isSafeInteger(value) && value>0;
export const attachmentBudgetLabel=(controls:AttachmentControls)=>`до ${(controls.maxBytes??0)/(1024*1024)} МБ суммарно`;
export const sameAttachmentOwner=(a:AttachmentControls,b:AttachmentControls)=>Boolean(a.target&&exact(b.target,a.target)&&a.instanceRef===b.instanceRef&&a.sessionRef===b.sessionRef);
export function attachmentBudgetError(controls:AttachmentControls,sizes:readonly number[]):string|undefined {
  if(!controls.maxFiles||!controls.maxBytes) return attachmentUnavailable;
  if(sizes.length>controls.maxFiles) return `Можно прикрепить до ${controls.maxFiles} файлов.`;
  if(sizes.some(size=>!Number.isSafeInteger(size)||size<0)||sizes.reduce((total,size)=>total+size,0)>controls.maxBytes) return `Вложения: ${attachmentBudgetLabel(controls)}.`;
}

/** Recheck the exact target before an existing draft or outbox entry is sent. */
export function attachmentsBlocked(controls: AttachmentControls, target: Target, files?: readonly {kind?: string; bytes?:number}[]): boolean {
  return Boolean(files?.length && (!exact(controls.target, target) || (files.every(file=>typeof file.bytes==="number") && attachmentBudgetError(controls,files.map(file=>file.bytes!))) || files.some(file =>
    file.kind === "file" ? !controls.fileInput : file.kind === undefined || file.kind === "image" ? !controls.imageInput : true)));
}

/** Read only the file explicitly selected in this composer. */
export async function composerAttachmentBody(file: File): Promise<string> {
  return new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result).split(",")[1]);
    reader.onerror = () => reject(new Error("Не удалось прочитать файл."));
    reader.readAsDataURL(file);
  });
}

export async function uploadComposerAttachments<T>(files: FileList, controls: AttachmentControls, existing: readonly {bytes:number}[],
  send: (file: File, dataBase64: string) => Promise<T>, saved: (item: T) => void): Promise<void> {
  const selected=Array.from(files), error=attachmentBudgetError(controls,[...existing.map(f=>f.bytes),...selected.map(f=>f.size)]);
  if(error) throw new Error(error);
  for (const file of selected) saved(await send(file, await composerAttachmentBody(file)));
}
