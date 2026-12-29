import * as React from 'react';
import {canDeleteOutboxEntry,canSteerOutboxEntry,isOutboxUnfinished,outboxStatusLabel,type OutboxEntry,type DeliveryMode,type MessageAdmissionDispatcher} from './composer-delivery.js';
import {ComposerSendControl,QueueProcessingControl,VoiceComposerControl,isComposerSubmitShortcut} from './composer-controls.js';
import {AutopilotGoalPanel,UnfinishedGoalLink} from './autopilot-goal-panel.js';
import {QuotaStopLine} from './quota-recovery-controls.js';
import {integratorEventDisplay,readSessionQueueProcessing,submitSessionQueueProcessing,type TranscriptView} from './fleet/RemoteSessionView.js';
import {ServiceTierControl,ServiceTierPanel,type ServiceTierControlState} from './service-tier-control.js';
import {creationModels} from './creation-models.js';
import {runAutomationWrite} from './harness-automation-settings.js';
import {currentModelOption,shortModelLabel,modelOptionLabel,modelSourceLabel} from './model-chip.js';
import {sessionKey as keyOf} from './session-list.js';
import type {HerderSession} from './session-activity-panel.js';
import type {HarnessCapabilities,SessionMessageView} from '../types/index.js';
import './composer-queue.css';

export interface UploadedImage { id: string; fileName: string; mimeType: string; bytes: number; url: string; kind?: "image" | "file" }

type Address = Pick<OutboxEntry, 'hostId'>;

export type DetailPin = {key:string; scope:unknown; hostId?:string};
export function pinnedHost(pin: DetailPin | undefined, key: string, scope: unknown, candidate?: string) {
  return pin?.key === key && pin.scope === scope ? pin.hostId ?? candidate : candidate;
}

export const draftKey = (sessionKey?: string, hostId?: string) => JSON.stringify([sessionKey, hostId]);

/** A selection round-trip (A → B → A) still invalidates pending preparation. */
export function useAttachmentEpoch(sessionKey?:string,hostId?:string){
  const epoch=React.useRef(0);
  React.useLayoutEffect(()=>{epoch.current++;},[sessionKey,hostId]);
  return epoch;
}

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

export const canEditQueuedEntry=(entry:OutboxEntry)=>entry.mode==='queue'&&entry.status==='ready'&&!entry.jobId&&!entry.nativeTurnId;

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

type AttachmentKind = "image" | "file";
type FileFacts = {size:number;type:string};
type PhotoAction = {action:"keep"|"shrink";maxBytes:number};
type AttachmentPlan = {kind:"ready";plan:PhotoAction[]}|{kind:"refuse";error:string};
const MAX_PHOTO_DECODE_BYTES=16*1024*1024;
const PHOTO_TYPES=["image/jpeg","image/png","image/webp"];

export function planComposerAttachments(controls:AttachmentControls,existing:readonly number[],files:readonly FileFacts[],kind:AttachmentKind):AttachmentPlan {
  const refuse=(error:string):AttachmentPlan=>({kind:"refuse",error});
  if(!controls.target||!controls.instanceRef||!controls.sessionRef||!(kind==="image"?controls.imageInput:controls.fileInput))return refuse(attachmentUnavailable);
  const sizes=[...existing,...files.map(file=>file.size)];
  const error=attachmentBudgetError(controls,sizes);
  if(!error)return {kind:"ready",plan:files.map(file=>({action:"keep",maxBytes:file.size}))};
  if(!controls.maxBytes||!controls.maxFiles||sizes.length>controls.maxFiles||sizes.some(size=>!Number.isSafeInteger(size)||size<0)||kind!=="image")return refuse(error);
  const photos=files.map((file,index)=>({file,index})).filter(({file})=>PHOTO_TYPES.includes(file.type)&&file.size<=MAX_PHOTO_DECODE_BYTES).sort((a,b)=>a.file.size-b.file.size);
  const resizable=new Set(photos.map(({index})=>index));
  let remaining=controls.maxBytes-existing.reduce((a,b)=>a+b,0)-files.reduce((sum,file,index)=>sum+(resizable.has(index)?0:file.size),0);
  if(!photos.length||remaining<=0)return refuse(error);
  const plan:PhotoAction[]=files.map(file=>({action:"keep",maxBytes:file.size}));
  for(let offset=0;offset<photos.length;offset++){
    const {file,index}=photos[offset],share=Math.floor(remaining/(photos.length-offset));
    const maxBytes=Math.min(file.size,share);
    if(maxBytes<=0&&file.size>0)return refuse(error);
    plan[index]={action:file.size<=share?"keep":"shrink",maxBytes};
    remaining-=maxBytes;
  }
  return {kind:"ready",plan};
}

export function photoDimensions(width:number,height:number,maxEdge:number):{width:number;height:number}{
  if(!positiveInteger(width)||!positiveInteger(height)||!positiveInteger(maxEdge))throw new Error("Не удалось определить размер фото.");
  const scale=Math.min(1,maxEdge/Math.max(width,height));
  return {width:Math.max(1,Math.round(width*scale)),height:Math.max(1,Math.round(height*scale))};
}

type PhotoHeader={width:number;height:number;animated:boolean};
const headerError=()=>new Error("Не удалось определить размер фото.");
const asciiAt=(bytes:Uint8Array,offset:number,text:string)=>offset>=0&&offset+text.length<=bytes.length&&[...text].every((char,index)=>bytes[offset+index]===char.charCodeAt(0));
const viewOf=(bytes:Uint8Array)=>new DataView(bytes.buffer,bytes.byteOffset,bytes.byteLength);
const little24=(bytes:Uint8Array,offset:number)=>bytes[offset]+bytes[offset+1]*256+bytes[offset+2]*65536;

/** Read only IFD0 orientation; the browser applies the actual pixel transform. */
function exifOrientation(bytes:Uint8Array):number {
  const start=asciiAt(bytes,0,"Exif\0\0")?6:0;
  if(bytes.length-start<8)return 1;
  const view=viewOf(bytes),little=asciiAt(bytes,start,"II");
  if(!little&&!asciiAt(bytes,start,"MM")||view.getUint16(start+2,little)!==42)return 1;
  const offset=start+view.getUint32(start+4,little);
  if(offset<start+8||offset+2>bytes.length)return 1;
  const count=view.getUint16(offset,little);
  for(let i=0;i<count&&offset+2+(i+1)*12<=bytes.length;i++){
    const row=offset+2+i*12;
    if(view.getUint16(row,little)===0x112&&view.getUint16(row+2,little)===3&&view.getUint32(row+4,little)===1){
      const value=view.getUint16(row+8,little);return value>=1&&value<=8?value:1;
    }
  }
  return 1;
}

export function photoHeader(bytes:Uint8Array,type:string):PhotoHeader {
  const view=viewOf(bytes);
  let width=0,height=0,orientation=1,animated=false;
  if(type==="image/jpeg"){
    if(bytes[0]!==255||bytes[1]!==216||bytes[2]!==255)throw new Error("Содержимое файла не соответствует формату JPEG.");
    for(let at=2;at<bytes.length;){
      if(bytes[at++]!==255)throw headerError();
      while(bytes[at]===255)at++;
      const marker=bytes[at++];
      if(marker===0xda||marker===0xd9)break;
      if(marker===0x01||(marker>=0xd0&&marker<=0xd7))continue;
      if(at+2>bytes.length)throw headerError();
      const length=view.getUint16(at),data=at+2,end=at+length;
      if(length<2||end>bytes.length)throw headerError();
      if(marker===0xe1&&asciiAt(bytes,data,"Exif\0\0"))orientation=exifOrientation(bytes.subarray(data,end));
      if([0xc0,0xc1,0xc2,0xc3,0xc5,0xc6,0xc7,0xc9,0xca,0xcb,0xcd,0xce,0xcf].includes(marker)){
        if(length<8)throw headerError();
        height=view.getUint16(data+1);width=view.getUint16(data+3);
      }
      at=end;
    }
  }else if(type==="image/png"){
    if(bytes.length<33||view.getUint32(0)!==0x89504e47||view.getUint32(4)!==0x0d0a1a0a||view.getUint32(8)!==13||!asciiAt(bytes,12,"IHDR"))throw headerError();
    width=view.getUint32(16);height=view.getUint32(20);
    for(let at=8;at+12<=bytes.length;){
      const size=view.getUint32(at),data=at+8,end=data+size;
      if(end+4>bytes.length)throw headerError();
      if(asciiAt(bytes,at+4,"acTL"))animated=true;
      if(asciiAt(bytes,at+4,"eXIf"))orientation=exifOrientation(bytes.subarray(data,end));
      at=end+4;
      if(asciiAt(bytes,data-4,"IEND"))break;
    }
  }else if(type==="image/webp"){
    if(bytes.length<20||!asciiAt(bytes,0,"RIFF")||!asciiAt(bytes,8,"WEBP")||view.getUint32(4,true)+8!==bytes.length)throw headerError();
    for(let at=12;at+8<=bytes.length;){
      const size=view.getUint32(at+4,true),data=at+8,end=data+size;
      if(end+(size%2)>bytes.length)throw headerError();
      if(asciiAt(bytes,at,"VP8X")){
        if(size!==10)throw headerError();
        animated=animated||Boolean(bytes[data]&2);
        width=little24(bytes,data+4)+1;height=little24(bytes,data+7)+1;
      }else if(asciiAt(bytes,at,"VP8L")&&!width){
        if(size<5||bytes[data]!==0x2f)throw headerError();
        const bits=view.getUint32(data+1,true);width=(bits&0x3fff)+1;height=((bits>>>14)&0x3fff)+1;
      }else if(asciiAt(bytes,at,"VP8 ")&&!width){
        if(size<10||bytes[data+3]!==0x9d||bytes[data+4]!==1||bytes[data+5]!==0x2a)throw headerError();
        width=view.getUint16(data+6,true)&0x3fff;height=view.getUint16(data+8,true)&0x3fff;
      }
      if(asciiAt(bytes,at,"ANIM")||asciiAt(bytes,at,"ANMF"))animated=true;
      if(asciiAt(bytes,at,"EXIF"))orientation=exifOrientation(bytes.subarray(data,end));
      at=end+(size%2);
    }
  }else throw headerError();
  if(!positiveInteger(width)||!positiveInteger(height))throw headerError();
  return orientation>=5?{width:height,height:width,animated}:{width,height,animated};
}

export function photoDecodeDimensions(header:PhotoHeader):{width:number;height:number}{
  if(header.animated)throw new Error("Анимация не уменьшается автоматически. Выберите файл в пределах лимита.");
  if(!positiveInteger(header.width)||!positiveInteger(header.height)||header.width*header.height>64_000_000)throw new Error("Фото слишком большое для обработки в браузере.");
  return photoDimensions(header.width,header.height,2000);
}

/** Read a bounded source header, then ask the browser for an oriented, already
 * resized bitmap. Render only bounded pixels over white for JPEG encoding. */
export async function shrinkComposerPhoto(file:File,maxBytes:number):Promise<File>{
  if(!PHOTO_TYPES.includes(file.type)||file.size>MAX_PHOTO_DECODE_BYTES||!positiveInteger(maxBytes))throw new Error("Не удалось уменьшить фото.");
  const target=photoDecodeDimensions(photoHeader(new Uint8Array(await file.arrayBuffer()),file.type));
  const bitmap=await createImageBitmap(file,{imageOrientation:"from-image",resizeWidth:target.width,resizeHeight:target.height,resizeQuality:"high"});
  try{
    if(bitmap.width!==target.width||bitmap.height!==target.height)throw new Error("Не удалось уменьшить фото с правильной ориентацией.");
    const canvas=document.createElement("canvas"),context=canvas.getContext("2d");
    if(!context)throw new Error("Не удалось уменьшить фото.");
    let edge=Math.max(bitmap.width,bitmap.height);
    for(let attempt=0;attempt<4;attempt++){
      const dimensions=photoDimensions(bitmap.width,bitmap.height,edge);
      canvas.width=dimensions.width;canvas.height=dimensions.height;
      context.fillStyle="#fff";context.fillRect(0,0,canvas.width,canvas.height);
      context.drawImage(bitmap,0,0,canvas.width,canvas.height);
      const blob=await new Promise<Blob|null>(resolve=>canvas.toBlob(resolve,"image/jpeg",0.85));
      if(!blob||blob.type!=="image/jpeg"||!blob.size)throw new Error("Не удалось уменьшить фото.");
      const name=file.type==="image/jpeg"?file.name:file.name.replace(/\.[^./\\]+$/,"")+".jpg";
      if(blob.size<=maxBytes&&blob.size<file.size)return new File([blob],name,{type:"image/jpeg",lastModified:file.lastModified});
      if(edge<=640)break;
      edge=Math.max(640,Math.min(edge-1,Math.floor(edge*Math.min(0.85,Math.sqrt(maxBytes/blob.size)*0.95))));
    }
    throw new Error("Фото не помещается в оставшийся лимит вложений.");
  }finally{bitmap.close();}
}

export const photoReductionLabel=(bytes:number)=>`Фото уменьшено до ${(bytes/(1024*1024)).toLocaleString("ru-RU",{maximumFractionDigits:2})} МБ`;

type PreparedAttachment={file:File;reducedBytes?:number};
type UploadOptions={kind:AttachmentKind;current:()=>AttachmentControls|undefined;resize?:(file:File,maxBytes:number)=>Promise<File>};

export async function uploadComposerAttachments<T>(files: FileList, controls: AttachmentControls, existing: readonly {bytes:number}[],
  send: (file: File, dataBase64: string) => Promise<T>, saved: (item: T, prepared:PreparedAttachment) => void,options:UploadOptions): Promise<void> {
  const selected=Array.from(files),prior=existing.map(file=>file.bytes),plan=planComposerAttachments(controls,prior,selected,options.kind);
  if(plan.kind==="refuse")throw new Error(plan.error);
  const current=()=>{const value=options.current();if(!value||!sameAttachmentOwner(controls,value)||!(options.kind==="image"?value.imageInput:value.fileInput))throw new Error(attachmentUnavailable);return value;};
  const prepared:PreparedAttachment[]=[];
  for(const [index,file] of selected.entries()){
    current();
    const action=plan.plan[index];
    if(action.action==="keep"){prepared.push({file});continue;}
    const reduced=await (options.resize??shrinkComposerPhoto)(file,action.maxBytes);
    current();
    if(reduced.type!=="image/jpeg"||!reduced.size||reduced.size>action.maxBytes||reduced.size>=file.size)throw new Error("Фото не помещается в оставшийся лимит вложений.");
    prepared.push({file:reduced,reducedBytes:reduced.size});
  }
  const validate=()=>{const error=attachmentBudgetError(current(),[...prior,...prepared.map(item=>item.file.size)]);if(error)throw new Error(error);};
  // Prepare the entire batch before any upload. Keep existing draft entries on a failure.
  validate();
  for(const item of prepared){
    const body=await composerAttachmentBody(item.file);
    validate();
    saved(await send(item.file,body),item);
  }
}

export const splitKey = (key: string) => {
  const separator = key.indexOf(":");
  return { harness: key.slice(0, separator), id: key.slice(separator + 1) };
};

export function outboxStatusUrl(sessionKey: string, inputId: string, hostId?: string): string {
  const {harness, id} = splitKey(sessionKey);
  return `/api/sessions/${encodeURIComponent(harness)}/${encodeURIComponent(id)}/message-status?inputId=${encodeURIComponent(inputId)}${hostId ? "&hostId=" + encodeURIComponent(hostId) : ""}`;
}

/** «12 мин 26 с» — длительность без секундной каши. */
const formatElapsed = (ms: number) => {
  const total = Math.max(0, Math.floor(ms / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  return hours ? `${hours} ч ${minutes} мин ${seconds} с` : `${minutes} мин ${seconds} с`;
};
/** Живой счётчик длительности: обновляет только себя, а не всю ленту переписки. */
function ActivityElapsed({ sinceMs, prefix = "Работает уже " }: { sinceMs?: number; prefix?: string }) {
  const [now, setNow] = React.useState(() => Date.now());
  const observedRef = React.useRef<number | undefined>(undefined);
  React.useEffect(() => {
    if (sinceMs) observedRef.current = undefined;
    else if (observedRef.current === undefined) observedRef.current = Date.now();
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [sinceMs]);
  const start = sinceMs ?? observedRef.current;
  return <>{prefix}{start === undefined ? "…" : formatElapsed(now - start)}</>;
}


type CreationApi = <T>(path: string, init?: RequestInit) => Promise<T>;
type CreationDraft = {harness: string; cwd: string; model: string; serviceTier: "normal" | "fast"};
const browserCreation = (harness: string) => harness === "chatgpt" || harness === "zai";

export function creationPayload(draft: CreationDraft, nowIso: string, uuid: string) {
  const {harness, cwd, model, serviceTier} = draft;
  const browser = browserCreation(harness);
  if (!browser && !cwd.trim()) return undefined;
  return {
    harness, name: `${harness.replace(/[^a-z0-9-]/gi, "-")}-${nowIso.replace(/[-:TZ.]/g, "").slice(0, 14)}-${uuid.slice(0, 8)}`,
    cwd: browser ? "/" : cwd.trim(), model: browser ? undefined : (model.trim() || undefined),
    ...(harness === "codex" ? {serviceTier} : {}),
  };
}

/** Local new-session draft and request lifecycle; App still owns navigation and machine selection. */
export function useCreateSession(api: CreationApi) {
  const [showCreateSession, setShowCreateSession] = React.useState(false);
  const [createHarness, setCreateHarness] = React.useState("fast-agent");
  const [createServiceTier, setCreateServiceTier] = React.useState<"normal" | "fast">("normal");
  const [createAdapters, setCreateAdapters] = React.useState<Array<{ id: string; name: string; active: boolean; ready: boolean; status: string }>>([]);
  const [createCwd, setCreateCwd] = React.useState("/home/roomhacker");
  const [cwdSuggestions, setCwdSuggestions] = React.useState<Array<{ name: string; path: string }>>([]);
  const [cwdSuggestionsOpen, setCwdSuggestionsOpen] = React.useState(false);
  const [createModel, setCreateModel] = React.useState("anthropic.MiniMax-M3.1-Flash");
  const [createModels, setCreateModels] = React.useState<string[]>([]);
  const [createModelsRefreshing, setCreateModelsRefreshing] = React.useState(false);
  const createModelRequestRef = React.useRef(0);
  const cwdRequestRef = React.useRef(0), createGate = React.useRef(false);
  const [creatingSession, setCreatingSession] = React.useState(false);
  const [createSessionError, setCreateSessionError] = React.useState<string>();
  const loadCreateModels = async (harness: string, preferCurrent = false, pollAttempt = 0) => {
    const requestId = ++createModelRequestRef.current;
    try {
      const result = await api<{ models?: string[]; refreshing?: boolean }>(`/api/models?harness=${encodeURIComponent(harness)}`);
      if (requestId !== createModelRequestRef.current) return;
      const models = creationModels(harness, Array.isArray(result.models) ? result.models : []);
      setCreateModels(models);
      setCreateModelsRefreshing(Boolean(result.refreshing));
      const preferredModel = models[0] || "";
      setCreateModel((current) => preferCurrent && current && models.includes(current) ? current : preferredModel);
      if (result.refreshing && pollAttempt < 5) {
        window.setTimeout(() => {
          if (requestId === createModelRequestRef.current) void loadCreateModels(harness, true, pollAttempt + 1);
        }, 700);
      }
    } catch {
      if (requestId !== createModelRequestRef.current) return;
      setCreateModels([]);
      setCreateModelsRefreshing(false);
      setCreateModel("");
    }
  };
  const loadCreateAdapters = async () => {
    try {
      const result = await api<{ adapters?: Array<{ id: string; name: string; active: boolean; ready: boolean; status: string;
        browserFeatures?: { chatCreation: boolean } }> }>("/api/adapters");
      setCreateAdapters(Array.isArray(result.adapters)
        ? result.adapters.filter(adapter => adapter.browserFeatures?.chatCreation !== false)
        : []);
    } catch {
      setCreateAdapters([
        { id: "opencode", name: "OpenCode", active: true, ready: true, status: "active" },
        { id: "claude", name: "Claude", active: true, ready: true, status: "active" },
        { id: "codex", name: "Codex", active: true, ready: true, status: "active" },
        { id: "qoder", name: "Qoder", active: false, ready: false, status: "disabled" },
        { id: "hermes", name: "Hermes", active: true, ready: true, status: "active" },
        { id: "zcode", name: "ZCode", active: true, ready: true, status: "active" },
        { id: "fast-agent", name: "Fast Agent", active: true, ready: true, status: "active" },
      ]);
    }
  };
  const loadCwdSuggestions = async (value: string) => {
    const requestId = ++cwdRequestRef.current;
    if (!value.trim().startsWith("/") && !value.trim().startsWith("~")) { setCwdSuggestions([]); return; }
    try {
      const result = await api<{ dirs?: Array<{ name: string; path: string }> }>(`/api/fs/dirs?path=${encodeURIComponent(value.trim())}`);
      if (requestId !== cwdRequestRef.current) return;
      setCwdSuggestions(Array.isArray(result.dirs) ? result.dirs : []);
      setCwdSuggestionsOpen(true);
    } catch {
      if (requestId !== cwdRequestRef.current) return;
      setCwdSuggestions([]);
    }
  };
  const browserNewChat = browserCreation(createHarness);
  const createNewSession = async (onCreated: (harness: string, id: string) => void) => {
    if ((!browserNewChat && !createCwd.trim()) || creatingSession) return;
    await runAutomationWrite(createGate, async () => {
      setCreatingSession(true);
      setCreateSessionError(undefined);
      try {
        const payload = creationPayload({harness: createHarness, cwd: createCwd, model: createModel, serviceTier: createServiceTier}, new Date().toISOString(), crypto.randomUUID());
        if (!payload) return;
        const created = await api<{ sessionId?: string }>("/api/sessions", {method: "POST", body: JSON.stringify(payload)});
        if (!created.sessionId) throw new Error("Сервер не вернул созданную сессию");
        setShowCreateSession(false);
        onCreated(createHarness, created.sessionId);
      } catch (error) { setCreateSessionError((error as Error).message); }
      finally { setCreatingSession(false); }
    });
  };
  return {showCreateSession, setShowCreateSession, createHarness, setCreateHarness, createServiceTier, setCreateServiceTier,
    createAdapters, createCwd, setCreateCwd, cwdSuggestions, cwdSuggestionsOpen, setCwdSuggestionsOpen,
    createModel, setCreateModel, createModels, setCreateModels, createModelsRefreshing, creatingSession,
    createSessionError, setCreateSessionError, loadCreateModels, loadCreateAdapters, loadCwdSuggestions, browserNewChat, createNewSession};
}

/** App-owned composer render data: existing state, refs, and callbacks only. */
type ComposerStackData = {
  goalAllowed: boolean; goalCommandUnavailable: boolean;
  outbox: OutboxEntry[]; dismissOutboxEntry: (inputId: string) => void; checkOutboxEntry: (entry: OutboxEntry) => Promise<void>;
  currentLocalTranscript?: TranscriptView; detailsVerified: boolean; cachedDetails: boolean;
  details: {session: HerderSession; messages: SessionMessageView[]; history?: {source:string}} | null; activeKey?: string; activeSession?: HerderSession;
  sending: boolean; activeOutbox: OutboxEntry[]; scopedOutbox: OutboxEntry[]; creation: ReturnType<typeof useCreateSession>;
  sessionActivity?: {kind: string; label: string}; runningSince?: number; cancellingOutbox: ReadonlySet<string>;
  messageDispatcherRef: React.RefObject<MessageAdmissionDispatcher>;
  harnessAdapters: {id: string; capabilities?: Partial<HarnessCapabilities> | null}[];
  steerOutboxEntry: (inputId: string) => Promise<void>; deleteOutboxEntry: (inputId: string) => Promise<void>;
  editOutboxEntry: (inputId: string) => void; retryOutboxEntry: (inputId: string) => Promise<void>;
  queueEdit?: {inputId: string; sessionKey: string; draft: string; images: UploadedImage[]}; cancelQueueEdit: () => void; queueEditError: string;
  createNewSession: () => Promise<void>; submitComposerGoal: (mode?: DeliveryMode) => boolean; isResumeMode: boolean;
  runAction: (action: "resume" | "stop" | "recover") => Promise<void>; sendMessage: (mode?: DeliveryMode) => Promise<void>;
  directory: {hosts: readonly {hostId: string; label: string}[]; localHostId: string};
  setFleetCreationMode: React.Dispatch<React.SetStateAction<boolean>>; setShowFleet: React.Dispatch<React.SetStateAction<boolean>>;
  supportsImages: boolean; readOnlySession: boolean; imageInputRef: React.RefObject<HTMLInputElement | null>;
  setAttachmentMenuOpen: React.Dispatch<React.SetStateAction<boolean>>; uploadImages: (files: FileList | null, kind?: "image" | "file") => Promise<void>;
  supportsFiles: boolean; fileInputRef: React.RefObject<HTMLInputElement | null>; attachmentMenuOpen: boolean; imageUploading: boolean;
  nativeGoalAllowed: boolean; openNativeGoal: () => void; attachmentControlRef: React.RefObject<AttachmentControls>; openCreateSession: () => void;
  effectiveDeliveryMode: DeliveryMode; deliveryMenuOpen: boolean; setDeliveryMenuOpen: React.Dispatch<React.SetStateAction<boolean>>; deliveryModeChoice: React.ReactNode;
  composerImages: (UploadedImage & {reducedPhotoBytes?: number})[]; imageError?: string;
  setComposerImages: React.Dispatch<React.SetStateAction<(UploadedImage & {reducedPhotoBytes?: number})[]>>;
  archivedSession: boolean; composerTextareaRef: React.RefObject<HTMLTextAreaElement | null>; composer: string; setComposer: React.Dispatch<React.SetStateAction<string>>;
  serviceTierControl: ServiceTierControlState; composerModel?: string; modelSwitchHarness?: string; modelMenuOpen: boolean;
  modelSwitching: boolean; toggleModelMenu: () => void; composerModelPending: boolean; modelSwitchError?: string; modelOptionsLoading: boolean;
  modelOptionsHarness?: string; modelOptions: string[]; changeSessionModel: (model: string) => Promise<void>;
  appendVoiceTranscript: (transcript: string, targetKey: string) => void; stopError?: string; stopSending: boolean;
  supportsSteer: boolean; canOfferSendMode: boolean; clickSendButton: (mode?: DeliveryMode) => void;
};

export function ComposerStack({data}: {data: ComposerStackData}) {
  const {
    goalAllowed, goalCommandUnavailable, outbox, dismissOutboxEntry, checkOutboxEntry, currentLocalTranscript, detailsVerified,
    cachedDetails, details, activeKey, activeSession, sending, activeOutbox, scopedOutbox,
    creation, sessionActivity, runningSince, cancellingOutbox, messageDispatcherRef, harnessAdapters, steerOutboxEntry,
    deleteOutboxEntry, editOutboxEntry, retryOutboxEntry, queueEdit, cancelQueueEdit, queueEditError, createNewSession,
    submitComposerGoal, isResumeMode, runAction, sendMessage, directory, setFleetCreationMode, setShowFleet,
    supportsImages, readOnlySession, imageInputRef, setAttachmentMenuOpen, uploadImages, supportsFiles, fileInputRef,
    attachmentMenuOpen, imageUploading, nativeGoalAllowed, openNativeGoal, attachmentControlRef, openCreateSession, effectiveDeliveryMode,
    deliveryMenuOpen, setDeliveryMenuOpen, deliveryModeChoice, composerImages, imageError, setComposerImages, archivedSession,
    composerTextareaRef, composer, setComposer, serviceTierControl, composerModel, modelSwitchHarness, modelMenuOpen,
    modelSwitching, toggleModelMenu, composerModelPending, modelSwitchError, modelOptionsLoading, modelOptionsHarness, modelOptions,
    changeSessionModel, appendVoiceTranscript, stopError, stopSending, supportsSteer, canOfferSendMode, clickSendButton
  } = data;
  const {showCreateSession, setShowCreateSession, createHarness, setCreateHarness, setCreateModel, setCreateModels, loadCreateModels, createAdapters,
    browserNewChat, createCwd, setCreateCwd, loadCwdSuggestions, setCwdSuggestionsOpen, cwdSuggestionsOpen, cwdSuggestions,
    createModels, createModel, createModelsRefreshing, createServiceTier, setCreateServiceTier, creatingSession, createSessionError} = creation;
  return <div className="composer-stack">
      {goalCommandUnavailable && <AutopilotGoalPanel commandUnavailable={goalCommandUnavailable} />}

      <UnaddressedQueue entries={outbox} onReviewed={dismissOutboxEntry} onCheck={checkOutboxEntry}/>
      {currentLocalTranscript && detailsVerified && !cachedDetails && details?.session && keyOf(details.session) === activeKey && details.session.hostId === currentLocalTranscript.scope.hostId && activeSession?.status !== "running" && <QuotaStopLine proof={currentLocalTranscript.quotaStop} status={details.session.status} held={details.session.meta?.humanStopHeld} timestamps={[...currentLocalTranscript.events.map(event=>integratorEventDisplay(event).message.timestamp),...details.messages.map(message=>message.timestamp)]} pending={sending || activeOutbox.length > 0 || scopedOutbox.some(entry => entry.sessionKey === activeKey && entry.createdAt >= (currentLocalTranscript.quotaStop?.observedAtMs ?? 0))}/> }<div className="activity-slot">{!showCreateSession && !readOnlySession && details && sessionActivity && <div className={`activity-line activity-${sessionActivity.kind}`} role="status" aria-live="polite"><span className="pulse-dot" aria-hidden="true" />{activeSession?.status === "running" && !sending ? <span><ActivityElapsed sinceMs={runningSince} />{sessionActivity.label ? <em className="activity-detail"> · {sessionActivity.label}</em> : null}</span> : <span>{sessionActivity.label}</span>}</div>}</div>
      {!showCreateSession && activeSession?.harness === "zcode" && activeSession.hostId && <QueueProcessingControl target={{hostId:activeSession.hostId,harness:activeSession.harness,sessionId:activeSession.id}} readState={readSessionQueueProcessing} resume={submitSessionQueueProcessing}/>}
      {activeOutbox.length>0&&<ComposerQueue entries={activeOutbox} busy={cancellingOutbox} pending={id=>messageDispatcherRef.current.hasPending(id)} canSteer={entry=>canSteerOutboxEntry(entry,splitKey(entry.sessionKey).harness,harnessAdapters.find(adapter=>adapter.id===splitKey(entry.sessionKey).harness)?.capabilities?.steer===true)} onSteer={id=>void steerOutboxEntry(id)} onCancel={id=>void deleteOutboxEntry(id)} onEdit={id=>void editOutboxEntry(id)} onCheck={entry=>void checkOutboxEntry(entry)} onRetry={id=>void retryOutboxEntry(id)} onDismiss={dismissOutboxEntry}/>}
      {queueEdit&&<div className="composer-queue-edit"><span>Редактирование сообщения очереди</span><button type="button" onClick={cancelQueueEdit}>Отмена редактирования</button></div>}
      {queueEditError&&<div className="composer-queue-edit-error" role="status">{queueEditError}</div>}
      {!showCreateSession && activeKey && details && readOnlySession && (cachedDetails || !["unavailable","unknown-draft"].includes(details.history?.source || "")) && <div className="chat-notice" role="status">
        {cachedDetails ? 'Сохранённая переписка. Отправка станет доступна после проверки соединения.' : archivedSession ? 'Чат в архиве.' : 'В этот чат нельзя писать.'}
        {!cachedDetails && <button type="button" className="quiet-button" onClick={openCreateSession}>Продолжить в новом чате</button>}
      </div>}
      {((activeKey && !readOnlySession) || showCreateSession) && <form className="composer" data-creating={showCreateSession} onSubmit={(event) => { event.preventDefault(); if(showCreateSession){void createNewSession();return;} if (submitComposerGoal()) return; if (isResumeMode && !queueEdit) void runAction("resume"); else void sendMessage(); }}>
        {showCreateSession && <div className="composer-create-panel"><div className="composer-create-machine"><button type="button" className="quiet-button" onClick={() => setShowCreateSession(false)}>Отмена</button><span>Создание на машине: {directory.hosts.find(host => host.hostId === directory.localHostId)?.label || "Текущая машина"}</span><button type="button" className="quiet-button" onClick={() => {setFleetCreationMode(true);setShowFleet(true);}}>Выбрать другую машину</button></div>
          <div className="composer-create-row" data-codex={createHarness === "codex"}>
            <label>Агент<select value={createHarness} onChange={(event) => { const harness = event.target.value; setCreateHarness(harness); setCreateModel(""); setCreateModels([]); void loadCreateModels(harness); }}>{(createAdapters.length ? createAdapters : [{ id: "fast-agent", name: "Fast Agent", active: true, ready: true, status: "active" }]).map((adapter) => <option key={adapter.id} value={adapter.id} disabled={!adapter.active}>{adapter.name}{adapter.active ? "" : ` · ${adapter.status}`}</option>)}</select></label>
            {browserNewChat
              ? <p className="composer-create-browser-note" role="status">Пустой чат будет сохранён как локальный черновик. На сайте он появится после первого отправленного вами сообщения.</p>
              : <label className="cwd-picker">Папка<input value={createCwd} onChange={(event) => { const value = event.target.value; setCreateCwd(value); void loadCwdSuggestions(value); }} onFocus={() => void loadCwdSuggestions(createCwd.endsWith("/") ? createCwd : `${createCwd}/`)} onBlur={() => window.setTimeout(() => setCwdSuggestionsOpen(false), 120)} placeholder="/home/roomhacker/project" autoComplete="off" />{cwdSuggestionsOpen && cwdSuggestions.length > 0 && <div className="cwd-suggestions">{cwdSuggestions.map((item) => <button type="button" key={item.path} onMouseDown={(event) => event.preventDefault()} onClick={() => { setCreateCwd(`${item.path}/`); void loadCwdSuggestions(`${item.path}/`); }}><span className="cwd-folder">▱</span><span>{item.name}</span><small>{item.path}</small></button>)}</div>}</label>}
            {!browserNewChat && <label>Модель{createModels.length > 0 ? <select value={createModel} onChange={(event) => setCreateModel(event.target.value)}>{createModels.map((model) => <option key={model} value={model}>{model === "anthropic.MiniMax-M3.1-Flash" ? "MiniMax M3.1 Flash" : model}</option>)}</select> : createModelsRefreshing ? <select disabled><option>загрузка моделей…</option></select> : <input value={createModel} onChange={(event) => setCreateModel(event.target.value)} placeholder="Каталог недоступен. Введите модель" />}</label>}
            {createHarness === "codex" && <label>Режим Codex<select aria-label="Режим Codex" title="Fast расходует больше квоты." value={createServiceTier} onChange={(event) => setCreateServiceTier(event.target.value as "normal" | "fast")}><option value="normal">Normal</option><option value="fast">Fast</option></select></label>}
            <button type="button" className="primary-button composer-create-submit" disabled={creatingSession || (!browserNewChat && !createCwd.trim())} onClick={() => void createNewSession()}>{creatingSession ? "…" : "Создать"}</button>
          </div>
          {createSessionError && <div className="create-session-error">{createSessionError}</div>}
        </div>}
        {!showCreateSession && <><div className="composer-left">{supportsImages && !readOnlySession ? <input ref={imageInputRef} className="composer-file-input" type="file" disabled={Boolean(queueEdit)} accept="image/png,image/jpeg,image/webp" multiple aria-label="Прикрепить изображение" onChange={event => { setAttachmentMenuOpen(false); void uploadImages(event.target.files, "image"); }} /> : null}{supportsFiles && !readOnlySession ? <input ref={fileInputRef} className="composer-file-input" type="file" disabled={Boolean(queueEdit)} multiple aria-label="Прикрепить файл" onChange={event => { setAttachmentMenuOpen(false); void uploadImages(event.target.files, "file"); }} /> : null}{(goalAllowed || supportsImages || supportsFiles) && !readOnlySession ? <>
          <button type="button" className="composer-plus" aria-label="Добавить" title="Незавершённая работа и вложения" aria-haspopup="menu" aria-expanded={attachmentMenuOpen}
            disabled={imageUploading || !activeKey || Boolean(queueEdit)} onClick={() => setAttachmentMenuOpen(current => !current)}>+</button>
          {attachmentMenuOpen && <div className="composer-attachment-menu" role="menu" aria-label="Действия с сообщением">
            {nativeGoalAllowed && <button type="button" role="menuitem" onClick={openNativeGoal}>Цель <small>/goal</small></button>}
            {goalAllowed && <UnfinishedGoalLink menuItem onClick={() => setAttachmentMenuOpen(false)} />}
            {supportsImages && <button type="button" role="menuitem" onClick={() => { setAttachmentMenuOpen(false); imageInputRef.current?.click(); }}>Изображение <small>{attachmentBudgetLabel(attachmentControlRef.current)}</small></button>}
            {supportsFiles && <button type="button" role="menuitem" onClick={() => { setAttachmentMenuOpen(false); fileInputRef.current?.click(); }}>Файл <small>{attachmentBudgetLabel(attachmentControlRef.current)}</small></button>}
          </div>}
        </> : <button type="button" className={`composer-plus ${showCreateSession ? "active" : ""}`} aria-label="Новая сессия" title="Новая сессия агента" onClick={() => { if (showCreateSession) setShowCreateSession(false); else void openCreateSession(); }}>+</button>}{activeKey && !readOnlySession && <button type="button" className="composer-delivery-mode" aria-label="Режим отправки" title={effectiveDeliveryMode === "queue" ? "Поставить сообщение в очередь после ответа" : "Передать в текущий ход агента"} aria-expanded={deliveryMenuOpen} onClick={() => setDeliveryMenuOpen(current => !current)}><span aria-hidden="true">{effectiveDeliveryMode === "queue" ? "↳" : "↪"}</span><span className="composer-delivery-mode-chevron" aria-hidden="true">▾</span></button>}</div>
        {deliveryMenuOpen && <div className="composer-delivery-menu" role="dialog" aria-label="Когда отправлять сообщение">{deliveryModeChoice}</div>}
        {(composerImages.length > 0 || imageUploading || imageError) && <div className="composer-images">{composerImages.map(image => <div className="composer-image" key={image.id}>{image.kind === "file" ? <span className="composer-file-name">📎 {image.fileName}</span> : <img src={image.url} alt={image.fileName} />}{image.reducedPhotoBytes && <small>{photoReductionLabel(image.reducedPhotoBytes)}</small>}<button type="button" disabled={Boolean(queueEdit)} aria-label={`Убрать ${image.fileName}`} onClick={() => setComposerImages(current => current.filter(item => item.id !== image.id))}>×</button></div>)}{imageUploading && <span>Загружаю файл…</span>}{imageError && <span role="alert">{imageError}</span>}</div>}
          <textarea ref={composerTextareaRef} value={composer} onChange={(event) => setComposer(event.target.value)} placeholder={isResumeMode ? "Продолжите работу…" : activeKey ? "Работайте с агентом" : "Сначала выберите сессию"} disabled={!activeKey || readOnlySession} onKeyDown={(event) => {
            if (event.nativeEvent.isComposing) return;
            if (event.key === "Enter" && !event.shiftKey && submitComposerGoal()) { event.preventDefault(); return; }
            if (!isComposerSubmitShortcut(event)) return;
            event.preventDefault();
            if (isResumeMode && !queueEdit) void runAction("resume"); else void sendMessage();
          }} />
          {serviceTierControl.state && <ServiceTierControl key={`${directory.localHostId}:${activeSession?.id ?? "none"}`} model={shortModelLabel(composerModel).replace(/\$(?:max|high|low|enabled)$/, "")} {...serviceTierControl} />}
          {modelSwitchHarness && <button type="button" className={`composer-model ${modelMenuOpen ? "open" : ""}`} aria-label="Выбрать модель" aria-expanded={modelMenuOpen} aria-haspopup="listbox" disabled={modelSwitching} onClick={toggleModelMenu}>
            <span className="composer-model-name" title={composerModel ? modelOptionLabel(composerModel) : undefined}>{shortModelLabel(composerModel).replace(/\$(?:max|high|low|enabled)$/, "")}</span>
            {!activeSession?.model && <span className="composer-model-default">по умолчанию</span>}
            <span className="composer-model-chevron" aria-hidden="true">▾</span>
          </button>}
          {modelMenuOpen && modelSwitchHarness && <div className="composer-model-menu" role="listbox" aria-label={`Модели ${modelSwitchHarness}`}>
            {serviceTierControl.state && <ServiceTierPanel embedded model={shortModelLabel(composerModel).replace(/\$(?:max|high|low|enabled)$/, "")} {...serviceTierControl} />}
            <div className="composer-model-note">{composerModelPending ? "Выбранная модель применится со следующего ответа — нативная ещё не переключилась." : "Модель для следующих ответов в этой сессии. История сохраняется."}</div>
            {modelSwitchError && <div className="composer-model-note error" role="alert">{modelSwitchError}</div>}
            {modelOptionsLoading && <div className="composer-model-note">Загружаю модели…</div>}
            {!modelOptionsLoading && modelOptionsHarness === modelSwitchHarness && modelOptions.length === 0 && <div className="composer-model-note">Сервер не вернул моделей для {modelSwitchHarness}.</div>}
            {modelOptions.map((model) => <button type="button" role="option" aria-selected={model === currentModelOption(activeSession?.model, modelOptions)} className={model === currentModelOption(activeSession?.model, modelOptions) ? "current" : ""} key={model} onClick={() => void changeSessionModel(model)} title={model}>{modelOptionLabel(model)}{modelOptions.filter(option => shortModelLabel(option) === shortModelLabel(model)).length > 1 && <small className="model-provider">{modelSourceLabel(model)}</small>}</button>)}
          </div>}
          <VoiceComposerControl key={activeKey??"no-session"} sessionKey={activeKey??""} disabled={!activeKey||readOnlySession} onTranscript={appendVoiceTranscript} />
          {stopError && <span className="composer-stop-error" role="alert">{stopError}</span>}
          <ComposerSendControl className={isResumeMode?"resume-button":""} stop={(activeSession?.status === "running" || sending) ? { busy: stopSending, onStop: () => void runAction("stop") } : undefined} disabled={!activeKey||imageUploading||(!isResumeMode&&!composer.trim()&&!composerImages.length)} busy={false} supportsSteer={supportsSteer} allowModeChoice={canOfferSendMode} title={queueEdit?"Сохранить изменения в том же сообщении очереди":isResumeMode?"Возобновить работу в той же сессии":effectiveDeliveryMode==="queue"?"Отправить после ответа агента":"Передать в текущий ход агента"} label={queueEdit?"Сохранить сообщение очереди":isResumeMode?"Продолжить сессию":"Отправить сообщение"} icon={queueEdit?"↑":isResumeMode?<svg className="send-open-icon" viewBox="0 0 16 16" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round"><path d="M8 3H3v11h11V9M9 3h5v5M14 3 8 9" /></svg>:"↑"} onSend={clickSendButton} />
        </>}
      </form>}</div>;
}
