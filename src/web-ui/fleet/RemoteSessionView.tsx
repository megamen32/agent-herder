import { readingMarker,useReadingAnchor,ChatRead, turnRows } from "../message-activity.js";
import {SessionQuestions} from '../session-questions.js';
import {requestWithBusyRetry} from '../codex-navigation.js';
import { latestHistoryHarnesses, prependHistory, shouldLoadOlder, validHistoryCursor } from "../../core/history/older-history.js";
import {useHistoryUpdates,useHistoryScroll} from "../use-history-scroll.js";
import { verifiedDetailAttributes } from '../session-detail-identity.js';
import {useEffect,useMemo,useRef,useState,type ReactNode} from 'react';
import type {MeshAddress} from '../../mesh/protocol.js';
import type {FleetHost} from '../../mesh/fleet-contract.js';
import type {CodexHistoryItem,SessionMessageView} from '../../types/index.js';
import {codexHistoryEvent,codexHistoryImage,type CodexHistoryEvent} from '../codex-history.js';
export type NativeTranscriptAuthor = Readonly<{
  /** Present only when the source supplies an actual author/tool identity. */
  id?: string;
  kind: "human" | "assistant" | "tool" | "system" | "unknown";
  /** Keep native role labels separate from verified person identity. */
  sourceRole?: string;
}>;

export type NativeTranscriptEvent = Readonly<{
  /** Zero-based position in the native session's complete event stream. */
  sequence: number;
  /** Stable event identity within the exact native snapshot. */
  eventId: string;
  /** Original native ID when the export provides one. */
  nativeEventId?: string;
  kind: "message" | "tool_call" | "tool_result";
  author: NativeTranscriptAuthor;
  turnId?: string;
  timestamp?: string;
  text?: string;
  toolName?: string;
  toolCallId?: string;
  payload?: unknown;
}>;
import {createFleetClient} from './client.js';
import {ComposerSendControl,QueueProcessingControl,VoiceComposerControl,isComposerSubmitShortcut,type QueueProcessingRead,type QueueProcessingResumeResult,type QueueProcessingState,type QueueProcessingTarget} from '../composer-controls.js';
import {storedCopyLabel,type SessionViewCache} from './view-cache.js';
import {cacheableMessages} from '../session-sidebar.js';
import {fleetSessionLink} from './session-link.js';
import {remoteReadQuery,remoteSessionStorage} from './session-control.js';
import {fleetSessionStatus} from './session-labels.js';
import {readStoredOutbox,writeStoredOutbox,appendOutboxEntry,updateOutboxEntry,newInputId,classifyMessageDelivery,reconcileMessageStatus,deliveryConnectionFailure,outboxStatusLabel,readDefaultDeliveryMode,type OutboxEntry,type DeliveryMode} from '../composer-delivery.js';
import {projectDeliveredChat} from '../delivered-chat.js';
import {QuotaStopLine} from '../quota-recovery-controls.js';
type DotDisplay = {harness?:string;meta?:unknown};
function dotObservation(session: DotDisplay | undefined) {
 return session?.harness==='chatgpt' ? session.meta as {dotDisplayActivity?:unknown;dotDisplayObservedAtMs?:unknown}|undefined : undefined;
}
/** Presentation only. Native status continues to control sends and stops. */
export function dotDisplayActivity(session: DotDisplay | undefined, now=Date.now()): 'running'|'idle'|'unknown'|undefined {
 const {dotDisplayActivity:value,dotDisplayObservedAtMs:at}=dotObservation(session)??{};
 if(value==='unknown')return 'unknown';
 if(value!=='running'&&value!=='idle')return undefined;
 return typeof at==='number'&&Number.isSafeInteger(at)&&at>0&&now>=at&&now-at<30*60_000 ? value : 'unknown';
}
export function dotDisplayLabel(session: DotDisplay | undefined, now=Date.now()):string|undefined {
 const activity=dotDisplayActivity(session,now);
 if(activity===undefined)return undefined;
 if(activity==='unknown')return 'Статус не подтверждён';
 const at=dotObservation(session)?.dotDisplayObservedAtMs as number;
 const time=new Date(at).toLocaleTimeString('ru-RU',{hour:'2-digit',minute:'2-digit'});
 return `При последней проверке в ${time}: ${activity==='running'?'занят':'свободен'}`;
}

type View={hostId:string;details:{session:{id:string;harness:string;hostId?:string;title?:string;cwd?:string;model?:string;status?:string;meta?:{humanStopHeld?:unknown;dotDisplayActivity?:unknown}};historyUnavailable?:boolean;readOnly?:boolean;messages?:SessionMessageView[]}};
function matchesOwnerSession(address:MeshAddress,session:View['details']['session']|undefined):boolean {
 return session?.id===address.nativeSessionId&&session.harness===address.harness
  &&(session.hostId===undefined||session.hostId===address.hostId);
}
type DisplayTranscriptEvent = Omit<NativeTranscriptEvent,'sequence'> & {sequence?:number; displayMessage?:SessionMessageView};
export type TranscriptView={scope:{hostId:string;harness:string;nativeSessionId:string};events:(DisplayTranscriptEvent|CodexHistoryEvent)[];totalEvents?:number;unknownRoleCount?:number;order?:'latest';nextCursor:string|null;complete:boolean;source:string;quotaStop?:{state:string;observedAtMs:number}};
export type TranscriptUpdate = 'replace' | 'older' | 'refresh';
type TranscriptRouteResponse={session:{id:string;harness:string;status:string;lastActivity:string};transcript:TranscriptView;steerEndpoint:string};
type DisplayMessage={message:SessionMessageView;attribution:string;visualRole:string};
type NativeQueueProcessingState={autoDrain:boolean;baseRevision:number;pendingCount:number;oldestQueueItemId:string|null;nativeState:string;loaded:true;capability:'setAutoDrain'};
type QueueProcessingReadPayload={target:QueueProcessingTarget;state:NativeQueueProcessingState|null;canResume:boolean;humanStopHeld:boolean;error?:string};
type QueueResumeSubmissionPayload={target:QueueProcessingTarget;inputId:string;state:'queued'|'unknown'|'not_attempted'|'accepted';outcome?:string;status?:string;ok?:boolean;nativeState?:unknown;nonRetryable?:boolean;job?:{id:string;state:string;resultRef:string};error?:string};
type QueueResumeJobResult={ok:boolean;status:'accepted'|'stale-no-write'|'unknown'|'not-submitted';inputId:string;target?:QueueProcessingTarget;state?:unknown;outcome?:string;error?:string;nonRetryable?:boolean};
type QueueJobRead={job:{id:string;state:string;result?:unknown;error?:string}};
const sameQueueTarget=(left:QueueProcessingTarget|undefined,right:QueueProcessingTarget):boolean=>Boolean(left&&left.hostId===right.hostId&&left.harness===right.harness&&left.sessionId===right.sessionId);
const queueTargetPath=(target:QueueProcessingTarget):string=>`/api/sessions/zcode/${encodeURIComponent(target.sessionId)}/queue-processing?hostId=${encodeURIComponent(target.hostId)}`;
const queueStateForUi=(target:QueueProcessingTarget,state:NativeQueueProcessingState,canResume:boolean,error?:string):QueueProcessingState=>({
 ...target,scope:'session',loaded:state.loaded===true,canResume:canResume&&state.loaded===true,capability:state.capability,
 revision:state.baseRevision,autoDrain:state.autoDrain,pendingCount:state.pendingCount,oldestQueueItemId:state.oldestQueueItemId,
 nativeStatus:state.nativeState,...(error?{reason:error}:{})
});
export async function readSessionQueueProcessing(target:QueueProcessingTarget,fetcher:typeof fetch=fetch):Promise<QueueProcessingRead>{
 if(target.harness!=='zcode')return{available:false,reason:'Native queue processing is available only for ZCode sessions.'};
 const response=await fetcher(queueTargetPath(target),{credentials:'same-origin',cache:'no-store',signal:AbortSignal.timeout(10_000)});
 const payload=await response.json().catch(()=>undefined) as QueueProcessingReadPayload|{error?:string}|undefined;
 if(!response.ok)throw new Error((payload as {error?:string}|undefined)?.error||'Состояние native-очереди недоступно.');
 const value=payload as QueueProcessingReadPayload|undefined;
 if(!value||!sameQueueTarget(value.target,target))throw new Error('Ответ native-очереди относится к другой сессии или машине.');
 if(value.humanStopHeld)return{available:false,reason:value.error||'Обработка удерживается HumanStop; команда не отправлена.'};
 if(!value.state)return{available:false,reason:value.error||'Native-сессия не загружена или очередь недоступна.'};
 const state=value.state;
 if(typeof state.autoDrain!=='boolean'||!Number.isSafeInteger(state.baseRevision)||state.baseRevision<0
  ||!Number.isSafeInteger(state.pendingCount)||state.pendingCount<0||state.loaded!==true||state.capability!=='setAutoDrain')
  throw new Error('Состояние native-очереди неполное; команда не отправлена.');
 return{available:true,state:queueStateForUi(target,state,value.canResume===true,value.error)};
}
/** The receipt's native readback must be a real, safe-integer session snapshot. */
function queueReceiptState(target:QueueProcessingTarget,value:unknown):QueueProcessingState|undefined{
 const state=value as NativeQueueProcessingState|undefined;
 if(!state||typeof state.autoDrain!=='boolean'||!Number.isSafeInteger(state.baseRevision)||state.baseRevision<0
  ||!Number.isSafeInteger(state.pendingCount)||state.pendingCount<0||state.loaded!==true||state.capability!=='setAutoDrain'
  ||typeof state.nativeState!=='string'||!state.nativeState||!(state.oldestQueueItemId==null||typeof state.oldestQueueItemId==='string'))return undefined;
 return queueStateForUi(target,state,true);
}
const receiptReason=(reason:unknown,fallback:string):string=>typeof reason==='string'&&reason.trim()?reason:fallback;
const unknownQueueReceipt=(inputId:string,reason?:unknown):QueueProcessingResumeResult=>({inputId,status:'unknown',reason:receiptReason(reason,'Исход команды неизвестен; повтор не выполняется.')});
const acceptedQueueReadback=(state:QueueProcessingState|undefined,expectedRevision:number):boolean=>Boolean(state?.autoDrain&&state.revision>=expectedRevision);

/** A present malformed flag or conflicting decision is never evidence of no write. */
function coherentQueueReceiptFields(value:{outcome?:unknown;status?:unknown;nonRetryable?:unknown;ok?:unknown}):boolean{
 const flag=(v:unknown)=>v===undefined||typeof v==='boolean';
 const text=(v:unknown)=>v===undefined||(typeof v==='string'&&v.length>0);
 return flag(value.nonRetryable)&&flag(value.ok)&&text(value.outcome)&&text(value.status)
  &&(value.outcome===undefined||value.status===undefined||value.outcome===value.status);
}

/** Pure decoder: a synchronous receipt is final, a 202 job alone can be polled. */
export function decodeQueueResumeSubmission(status:number,payload:unknown,target:QueueProcessingTarget,request:{inputId:string;expectedRevision:number}):QueueProcessingResumeResult|{jobId:string}{
 const value=payload as QueueResumeSubmissionPayload|undefined,{inputId,expectedRevision}=request;
 if(!value||!sameQueueTarget(value.target,target)||value.inputId!==inputId||!coherentQueueReceiptFields(value))return unknownQueueReceipt(inputId);
 const outcome=value.outcome??value.status;
 if(status===202&&value.state==='queued'&&(outcome===undefined||outcome==='queued')&&value.nonRetryable!==true&&value.ok!==false&&typeof value.job?.id==='string'&&value.job.id)return{jobId:value.job.id};
 if(status!==200||value.job)return unknownQueueReceipt(inputId,value.error);
 if(value.state==='unknown')return unknownQueueReceipt(inputId,value.error);
 const state=queueReceiptState(target,value.nativeState);
 if(value.state==='accepted'&&(outcome===undefined||outcome==='accepted')&&value.ok!==false&&acceptedQueueReadback(state,expectedRevision))
  return{inputId,status:'accepted',state,reason:'Настройка очереди подтверждена; запуск конкретного сообщения ещё не подтверждён.'};
 if(value.state==='not_attempted'&&value.nonRetryable===false&&value.ok!==true){
  if(outcome==='stale-no-write')return{inputId,status:'stale',state,reason:receiptReason(value.error,'Состояние очереди изменилось; обновите очередь перед новым действием.')};
  if(outcome===undefined||outcome==='not-submitted')return{inputId,status:'unsupported',state,reason:receiptReason(value.error,'Native-команда не была отправлена.')};
 }
 return unknownQueueReceipt(inputId);
}

/** A legacy job may omit its target only because its polling route is scoped to this exact command. */
export function decodeQueueResumeJob(payload:unknown,target:QueueProcessingTarget,request:{inputId:string;expectedRevision:number}):QueueProcessingResumeResult{
 const result=payload as QueueResumeJobResult|undefined,{inputId,expectedRevision}=request;
 if(!result||result.inputId!==inputId||(result.target!==undefined&&!sameQueueTarget(result.target,target))||!coherentQueueReceiptFields(result))return unknownQueueReceipt(inputId);
 const state=queueReceiptState(target,result.state);
 if(result.status==='accepted'&&result.ok===true&&acceptedQueueReadback(state,expectedRevision))return{inputId,status:'accepted',state,reason:'Настройка очереди подтверждена; запуск конкретного сообщения ещё не подтверждён.'};
 if(result.status==='stale-no-write'&&result.ok===false&&(result.nonRetryable===undefined||result.nonRetryable===false))return{inputId,status:'stale',state,reason:receiptReason(result.error,'Состояние очереди изменилось; обновите очередь перед новым действием.')};
 if(result.status==='not-submitted'&&result.ok===false&&(result.nonRetryable===undefined||result.nonRetryable===false))return{inputId,status:'unsupported',state,reason:receiptReason(result.error,'Native-команда не была отправлена.')};
 return unknownQueueReceipt(inputId,result.error);
}

export async function submitSessionQueueProcessing(
 target:QueueProcessingTarget,
 request:{inputId:string;expectedRevision:number},
 options:{fetcher?:typeof fetch;pause?:(ms:number)=>Promise<void>;now?:()=>number;maxWaitMs?:number}={}
):Promise<QueueProcessingResumeResult>{
 if(target.harness!=='zcode')throw new Error('Эта среда не поддерживает управление native-очередью.');
 const fetcher=options.fetcher??fetch,pause=options.pause??(ms=>new Promise(resolve=>setTimeout(resolve,ms))),now=options.now??Date.now,maxWaitMs=options.maxWaitMs??12_000;
 const post=await fetcher(queueTargetPath(target),{method:'POST',credentials:'same-origin',cache:'no-store',headers:{'content-type':'application/json'},body:JSON.stringify({hostId:target.hostId,inputId:request.inputId,expectedRevision:request.expectedRevision}),signal:AbortSignal.timeout(10_000)});
 const submission=decodeQueueResumeSubmission(post.status,await post.json().catch(()=>undefined),target,request);
 if(!('jobId' in submission))return submission;
 const jobId=submission.jobId,deadline=now()+maxWaitMs;
 for(let attempt=0;attempt<40&&now()<deadline;attempt++){
  const query=new URLSearchParams({hostId:target.hostId,harness:target.harness,sessionId:target.sessionId,inputId:request.inputId});
  const response=await fetcher(`/api/jobs/${encodeURIComponent(jobId)}?${query}`,{credentials:'same-origin',cache:'no-store',signal:AbortSignal.timeout(5_000)});
  const jobPayload=await response.json().catch(()=>undefined) as QueueJobRead|undefined;
  const job=jobPayload?.job;
  if(!response.ok||!job||job.id!==jobId)throw new Error('Исход фоновой команды неизвестен; повтор не выполняется.');
  if(job.state==='completed')return decodeQueueResumeJob(job.result,target,request);
  if(['failed','cancelled','interrupted'].includes(job.state))throw new Error(job.error||'Исход фоновой команды неизвестен; повтор не выполняется.');
  await pause(300);
 }
 throw new Error('Команда всё ещё выполняется или не получила подтверждения. Её inputId сохранён; повтор не выполняется.');
}
const LOCAL_TRANSCRIPT_HARNESSES = new Set([...latestHistoryHarnesses, "qoder"]);
export function localTranscriptAddressFor(hostId:string|undefined,session:{harness:string;id:string;remote?:boolean}|undefined,remoteSelection?:MeshAddress):MeshAddress|undefined{
 if(!hostId||!session||session.remote||remoteSelection||!LOCAL_TRANSCRIPT_HARNESSES.has(session.harness))return undefined;
 return {hostId,harness:session.harness,nativeSessionId:session.id};
}
export type TranscriptRequestToken={readonly sessionKey:string;readonly generation:number;readonly id:symbol};
export class TranscriptRequestOwner{
 private sessionKey:string;
 private generation=0;
 private active?:TranscriptRequestToken;
 constructor(sessionKey:string){this.sessionKey=sessionKey;}
 setSession(sessionKey:string):void{if(this.sessionKey===sessionKey)return;this.sessionKey=sessionKey;this.generation++;this.active=undefined;}
 begin(sessionKey:string):TranscriptRequestToken|null{
  if(sessionKey!==this.sessionKey||this.active)return null;
  this.generation++;
  const token=Object.freeze({sessionKey,generation:this.generation,id:Symbol(sessionKey)});
  this.active=token;return token;
 }
 isCurrent(token:TranscriptRequestToken):boolean{return this.sessionKey===token.sessionKey&&this.generation===token.generation;}
 finish(token:TranscriptRequestToken):boolean{if(!this.isCurrent(token)||this.active!==token)return false;this.active=undefined;return true;}
 cancel(sessionKey:string):void{if(this.sessionKey!==sessionKey)return;this.generation++;this.active=undefined;}
}
export function mergeTranscriptPageIfCurrent(current:TranscriptView|undefined,incoming:TranscriptView,owner:TranscriptRequestOwner,token:TranscriptRequestToken,update:TranscriptUpdate):TranscriptView|undefined{
 if(!owner.isCurrent(token))return current;
 if(update==='replace'||!current||current.scope.hostId!==incoming.scope.hostId||current.scope.harness!==incoming.scope.harness||current.scope.nativeSessionId!==incoming.scope.nativeSessionId)return incoming;
 if(update==='refresh'){
  const first=incoming.events[0]?.eventId;
  const boundary=current.events.findIndex(event=>event.eventId===first);
  if(incoming.source!==current.source||incoming.complete||boundary<=0)return incoming;
  return {...current,quotaStop:incoming.quotaStop,events:[...current.events.slice(0,boundary),...incoming.events]};
 }
 if(incoming.order==="latest")return {...incoming,events:prependHistory(current.events,incoming.events)};
 const seen=new Set(current.events.map(event=>event.eventId));
 const extra=incoming.events.filter(event=>!seen.has(event.eventId));
 return {...incoming,events:[...current.events,...extra]};
}
export function transcriptValueIfCurrent<T>(current:T,incoming:T,owner:TranscriptRequestOwner,token:TranscriptRequestToken):T{
 return owner.isCurrent(token)?incoming:current;
}
const client=createFleetClient();

function payloadText(value:unknown):string|undefined{
 if(value===undefined)return undefined;
 if(typeof value==='string')return value;
 try{return JSON.stringify(value);}catch{return '[native payload unavailable]';}
}

export function integratorEventDisplay(event:DisplayTranscriptEvent|CodexHistoryEvent):DisplayMessage{
 if(event.kind==='codex-item'){
  const {message}=event;
  return {message,attribution:message.role==='user'?'Пользователь':fallbackSessionAttribution(message.role),visualRole:message.role};
 }
 if (event.displayMessage) {
  const message = event.displayMessage;
  if (event.author.kind === "unknown" && message.role === "system") {
    const label = "Неизвестная роль";
    const visible = !message.text && !message.parts.length ? {...message, text: label} : message;
    return {message: visible, attribution: label, visualRole: "unknown"};
  }
  return {message, attribution:fallbackSessionAttribution(message.role),visualRole:message.role};
 }
 const {author}=event;
 let attribution='Неизвестный автор';
 if(event.kind==='tool_call')attribution=`Вызов инструмента · ${event.toolName??'неизвестный инструмент'}`;
 else if(event.kind==='tool_result')attribution=event.toolName?`Инструмент · ${event.toolName}`:'Неизвестный автор · tool';
 else if(author.kind==='assistant')attribution='Агент';
 else if(author.kind==='system')attribution='Система';
 else if(author.kind==='human')attribution='Пользователь';
 else if(author.kind==='tool')attribution=author.id?`Инструмент · ${author.id}`:'Инструмент';
 else if(author.sourceRole)attribution=author.sourceRole==='user'?'Пользователь':`Неизвестный автор · ${author.sourceRole}`;
 const role:SessionMessageView['role']=event.kind==='tool_result'||author.kind==='tool'?'tool':author.kind==='assistant'||event.kind==='tool_call'?'assistant':author.kind==='system'?'system':'user';
 const parts:SessionMessageView['parts']=event.kind==='tool_call'
  ?[{type:'tool_call',name:event.toolName,input:{callId:event.toolCallId,arguments:event.payload}}]
  :event.kind==='tool_result'
   ?[{type:'tool_result',name:event.toolName,input:{callId:event.toolCallId},output:payloadText(event.payload)}]
   :event.text!==undefined?[{type:'text',text:event.text}]:[];
 if(event.kind==='message'&&event.payload&&typeof event.payload==='object'&&'content' in event.payload&&Array.isArray(event.payload.content)){
  for(const part of event.payload.content){
   const image=part?.type==='input_image'?codexHistoryImage(part.image_url):undefined;
   if(image)parts.push(image);
  }
 }
 return {message:{id:event.eventId,role,...(event.turnId?{turnId:event.turnId}:{}),...(event.timestamp?{timestamp:event.timestamp}:{}),...(event.text!==undefined?{text:event.text}:{}),parts},attribution,visualRole:author.kind==='unknown'?(role==='user'?'user':'unknown'):author.kind};
}

export function HistoryRoleWarning({count}: {count?: number}) {
 return count ? <p role="status">Записей с неизвестной ролью: {count}. Они показаны с нейтральной подписью.</p> : null;
}

export function fallbackSessionAttribution(role:SessionMessageView['role']):string{
 return role==='user'?'Неизвестный автор · user':role==='tool'?'Инструмент':role==='system'?'Система':'Агент';
}

export function transcriptForAddress(transcript:TranscriptView|undefined,address:MeshAddress):TranscriptView|undefined{
 return transcript?.scope.hostId===address.hostId&&transcript.scope.harness===address.harness&&transcript.scope.nativeSessionId===address.nativeSessionId?transcript:undefined;
}

/** Finds only an exact native turn ID; never substitutes a nearby event. */
export function firstEventIndexForTurn(events:readonly {turnId?:string}[],turnId:string|undefined):number|undefined{
 if(!turnId)return undefined;
 const index=events.findIndex(event=>event.turnId===turnId);
 return index<0?undefined:index;
}

export async function fetchIntegratorTranscriptPage(input:{
 address:MeshAddress;expectedHostId:string;cursor?:string;latest?:boolean;remote?:boolean;fetcher?:typeof fetch;
 wait?:(ms:number)=>Promise<void>;
}):Promise<TranscriptRouteResponse>{
 const {address,cursor,latest,remote}=input;
 const limit=latest?100:50;
 const query=new URLSearchParams({limit:String(limit)});
 if(latest)query.set('order','latest');
 if(cursor!==undefined)query.set('cursor',cursor);
 const path=remote
  ? '/api/fleet/control?'+remoteReadQuery(address,{operation:'transcript',limit,cursor})
  : `/api/sessions/${encodeURIComponent(address.harness)}/${encodeURIComponent(address.nativeSessionId)}/transcript?${query}`;
 const value=await requestWithBusyRetry(async()=>{
  const response=await (input.fetcher??fetch)(path,{credentials:'same-origin',cache:'no-store'});
  const body=await response.json().catch(()=>undefined);
  if(!response.ok)throw new Error(typeof body?.error==='string'?body.error:'Свежая история сессии недоступна. Обновите страницу истории.');
  return body;
 },undefined,input.wait).catch((error:unknown)=>{
  if(error instanceof Error&&error.message==='node_busy')throw new Error('Сервер занят. Попробуйте обновить историю.');
  throw error;
 });
 const page=value?.transcript;
 if(value?.session?.id!==address.nativeSessionId||value.session.harness!==address.harness
  ||page?.scope?.hostId!==input.expectedHostId||page.scope.harness!==address.harness
  ||page.scope.nativeSessionId!==address.nativeSessionId){
  throw new Error('Ответ истории не относится к выбранной сессии и машине.');
 }
 if(latest){
  const nativeExport=address.harness!=='codex' && page.source==='native-complete-export';
  const eventPage=nativeExport || (address.harness==='codex' && page.source==='codex-rollout');
  const rows=eventPage?page.events:page.items;
  if(page.order!=='latest'||(!eventPage&&(address.harness!=='codex'||page.source!=='codex-app-server'))||!Array.isArray(rows)||rows.length>limit
   ||(page.nextCursor!==null&&(!validHistoryCursor(page.nextCursor)||page.nextCursor===cursor||!rows.length))||page.complete!==(page.nextCursor===null)){
   throw new Error('Машина не вернула запрошенную страницу последних событий.');
  }
  const events=eventPage?page.events:(page.items as CodexHistoryItem[]).map(codexHistoryEvent).reverse();
  return {...value,transcript:{scope:page.scope,order:'latest',nextCursor:page.nextCursor,complete:page.complete,source:page.source,unknownRoleCount:page.unknownRoleCount,quotaStop:page.quotaStop,events}};
 }
 if(!Array.isArray(page.events))throw new Error('Машина вернула некорректную историю сессии.');
 return value;
}

export function RemoteSessionView({address,host,scope,cache,onClose,groupWork,renderMessage}:{address:MeshAddress;host:FleetHost;scope:string;cache:SessionViewCache;onClose:()=>void;groupWork?:boolean;renderMessage?:(message:SessionMessageView,elapsedMs?:number)=>ReactNode}){
 const captured=useMemo(()=>Object.freeze({...address}),[address.hostId,address.harness,address.nativeSessionId]);
 const storage=useMemo(()=>remoteSessionStorage(window.localStorage,scope,captured),[scope,captured]);
 const key=JSON.stringify([captured.hostId,captured.harness,captured.nativeSessionId]);
 const transcriptOwner=useRef<TranscriptRequestOwner|null>(null);if(!transcriptOwner.current)transcriptOwner.current=new TranscriptRequestOwner(key);transcriptOwner.current.setSession(key);
 const [view,setView]=useState<View>(),[cached,setCached]=useState(false),[loading,setLoading]=useState(true),[error,setError]=useState(''),[text,setText]=useState(''),[mode,setMode]=useState<DeliveryMode>(()=>readDefaultDeliveryMode(window.localStorage));
 const [localHostId,setLocalHostId]=useState(''),[transcript,setTranscript]=useState<TranscriptView>(),[transcriptError,setTranscriptError]=useState(''),[loadingMore,setLoadingMore]=useState(false);
 const [entries,setEntries]=useState(()=>readStoredOutbox(storage)),[sending,setSending]=useState(false),[action,setAction]=useState<string>(),[actionUnknown,setActionUnknown]=useState(()=>storage.getItem('control-intent')!==null);
 const [away,setAway]=useState(false),[copyTime,setCopyTime]=useState<number>(),awayRef=useRef(false);
 const alive=useRef(true),busy=useRef(false),values=useRef(entries),reading=useRef<symbol | undefined>(undefined),live=useRef(false),scroll=useRef<HTMLDivElement>(null);
 const currentTranscript=transcriptForAddress(transcript,captured);
 const {rememberPosition,scrolledUp}=useHistoryScroll(scroll,currentTranscript);
 const captureReading=useReadingAnchor(scroll,key,currentTranscript??view);
 const latest=latestHistoryHarnesses.has(captured.harness);
 const currentView=view?.hostId===captured.hostId&&matchesOwnerSession(captured,view.details?.session)?view:undefined;
 const readOnly=currentView?.details.readOnly===true;
 const canReadTranscript=localHostId===captured.hostId||Boolean(latest&&currentView&&!readOnly);
 const put=(next:OutboxEntry[])=>{if(!writeStoredOutbox(storage,next))throw new Error('Не удалось сохранить отправку.');values.current=next;if(alive.current)setEntries(next);};
 const fresh=async(retry=false)=>{
  if(reading.current&&!retry)return;
  const attempt=reading.current=Symbol();
  try{const response=await client.control!(captured,{operation:'details'});if(response.status!==200)throw new Error('Свежая история выбранной сессии пока недоступна.');
   const details=response.body as View['details'];if(!matchesOwnerSession(captured,details?.session))throw new Error('Не удалось подтвердить выбранную сессию.');
   if(alive.current&&reading.current===attempt){const next={hostId:captured.hostId,details};if(awayRef.current)captureReading();live.current=true;setView(next);setCached(false);setError('');const {id,harness,hostId,title,cwd,model,status}=details.session;
    if(!details.historyUnavailable&&details.messages)void cache.put(scope,captured,{hostId:captured.hostId,details:{session:{id,harness,hostId,title,cwd,model,status},messages:cacheableMessages(details.messages)}});}
  }catch{if(alive.current&&reading.current===attempt){setError('Нет свежего подключения. Команды не отправляются.');}}
  finally{if(reading.current===attempt){reading.current=undefined;if(alive.current)setLoading(false);}}
 };
 const readTranscript=async(cursor?:string,update:TranscriptUpdate=cursor===undefined?'replace':'older')=>{
  if(!latest&&localHostId!==captured.hostId)return;
  const owner=transcriptOwner.current!,token=owner.begin(key);if(!token)return;
  const ownsRequest=()=>alive.current&&owner.isCurrent(token);
  setTranscriptError('');setLoadingMore(true);
  try{
   const result=await fetchIntegratorTranscriptPage({address:captured,expectedHostId:captured.hostId,cursor,latest,remote:latest&&captured.hostId!==localHostId});
   if(!ownsRequest())return;
   if(awayRef.current)captureReading();
   if(latest&&(cursor||update==='refresh'))rememberPosition(update==='refresh');
   setTranscript(current=>mergeTranscriptPageIfCurrent(current,result.transcript,owner,token,update));
  }catch(e){if(ownsRequest()){const message=e instanceof Error?e.message:'История сессии недоступна.';setTranscriptError(current=>ownsRequest()?message:current);}}
  finally{if(owner.finish(token)&&alive.current)setLoadingMore(false);}
 };
 const check=async(entry:OutboxEntry)=>{
  try{const r=await client.control!(captured,{operation:'message-status',inputId:entry.inputId});if(r.status!==200)return;const receipt=r.body as {inputId?:string};if(receipt.inputId!==entry.inputId)return;put(updateOutboxEntry(values.current,entry.inputId,reconcileMessageStatus(r.body,true)));}catch{/* receipt-only; never resend after a lost reply */}
 };
 useEffect(()=>{let active=true;client.hosts().then(result=>{if(active)setLocalHostId(result.defaultHostId);}).catch(()=>{});return()=>{active=false;};},[]);
 useEffect(()=>{
  setTranscript(undefined);setTranscriptError('');
  if(localHostId&&canReadTranscript)void readTranscript();
  return()=>transcriptOwner.current?.cancel(key);
 },[localHostId,captured,canReadTranscript]);
 useEffect(()=>{
  alive.current=true;let active=true;void cache.get<View>(scope,captured).then(r=>{if(active&&!live.current&&r?.value.hostId===captured.hostId&&matchesOwnerSession(captured,r.value.details?.session)){setView(r.value);setCached(true);setCopyTime(r.savedAt);}});void fresh();
  const timer=setInterval(()=>{void fresh();for(const entry of values.current)if(['sending','accepted','deferred','pending','unknown'].includes(entry.status))void check(entry);},5000);
  return()=>{active=false;alive.current=false;clearInterval(timer);};
 },[captured,scope,storage]);
 useHistoryUpdates(latest&&canReadTranscript?key:'',currentView&&!cached?(currentView.details.messages?.at(-1)?.id??''):undefined,
  !!currentTranscript&&!loadingMore,()=>void readTranscript(undefined,'refresh'));
 const projection=projectDeliveredChat(currentView?.details.messages??[],entries,key);
 const transcriptMessages=currentTranscript?.events.map(integratorEventDisplay);
 const detailsMessages=projection.messages.map(message=>({message,attribution:fallbackSessionAttribution(message.role),visualRole:message.role==='user'?'unknown':message.role}));
 const displayMessages=transcriptMessages??detailsMessages;
 useEffect(()=>{if(!away&&(!latest||!currentTranscript))scroll.current?.scrollTo({top:scroll.current.scrollHeight});},[latest,currentTranscript,displayMessages.length,entries.length]);
 const freshHistory=Boolean(currentView&&!cached&&!loading&&!error&&(!currentView.details.historyUnavailable||localHostId===captured.hostId&&!!currentTranscript));
 const available=freshHistory&&!readOnly;
 const readOlder=(top=0)=>{
  if(currentTranscript?.order==='latest'&&currentTranscript.nextCursor&&shouldLoadOlder(top,currentTranscript.nextCursor,loadingMore))void readTranscript(currentTranscript.nextCursor);
 };
 const refresh=()=>{void fresh(true);if(canReadTranscript)void readTranscript();};
 const submit=async(nextMode:DeliveryMode=mode)=>{
  if(!available||busy.current||!text.trim())return;
  const entry:OutboxEntry={inputId:newInputId(),sessionKey:key,text:text.trim(),mode:nextMode,createdAt:Date.now(),status:'sending'};
  busy.current=true;setSending(true);
  try{put(appendOutboxEntry(values.current,entry));setText('');
   const response=await client.control!(captured,{operation:'message',inputId:entry.inputId,message:entry.text,mode:entry.mode});
   put(updateOutboxEntry(values.current,entry.inputId,classifyMessageDelivery(response.body,response.status>=200&&response.status<300)));
  }catch(e){if(values.current.some(v=>v.inputId===entry.inputId)){try{put(updateOutboxEntry(values.current,entry.inputId,deliveryConnectionFailure(e)));}catch{}}if(alive.current)setError(e instanceof Error?e.message:'Доставка не подтверждена.');}
  finally{busy.current=false;if(alive.current){setSending(false);void fresh();}}
 };
 const control=async(operation:'stop'|'resume')=>{
  if(!available||busy.current||actionUnknown)return;
  busy.current=true;setAction(operation);
  try{storage.setItem('control-intent',JSON.stringify({operation,inputId:newInputId()}));const intent=JSON.parse(storage.getItem('control-intent')!);
   const r=await client.control!(captured,{operation,inputId:intent.inputId,...(operation==='resume'?{message:'Продолжи текущую задачу в этой же сессии. Если работа уже завершена, сообщи результат.'}:{})});
   if(r.status<200||r.status>=300||(r.body as {ok?:boolean})?.ok!==true)throw new Error('Результат команды не подтверждён. Повтор автоматически не выполняется.');
   // Successful existing owner API acknowledgement, not a business completion claim.
   storage.removeItem('control-intent');
  }catch(e){setActionUnknown(true);setError(e instanceof Error?e.message:'Результат команды неизвестен.');}
  finally{busy.current=false;if(alive.current){setAction(undefined);void fresh();}}
 };
 const link=fleetSessionLink(host,captured),session=currentView?.details.session;
 return <section className="chat-pane remote-chat-pane" {...verifiedDetailAttributes({id:captured.nativeSessionId,harness:captured.harness,hostId:captured.hostId},currentView?.details.session,freshHistory&&!error)} aria-label="Чат удалённой сессии">
  <header className="chat-header"><button className="quiet-button mobile-back" type="button" onClick={onClose}>← Сессии</button><div className="chat-heading"><h2>{session?.title??captured.nativeSessionId}</h2><span className="chat-session-state" title={session?.cwd}>{host.label} · {captured.harness} · {(dotDisplayLabel(session)??fleetSessionStatus(session?.status??'unknown'))} {session?.model?`· ${session.model}`:''}</span></div><div className="header-actions"><button type="button" className="quiet-button" onClick={refresh}>Обновить</button><button type="button" className="quiet-button" disabled={!available||!!action||actionUnknown} onClick={()=>void control('resume')}>{action==='resume'?'Продолжаю…':'Продолжить'}</button><button type="button" className="danger-button" disabled={!available||!!action||actionUnknown} onClick={()=>void control('stop')}>{action==='stop'?'Останавливаю…':'Остановить'}</button>{link&&<details><summary aria-label="Дополнительно">•••</summary><a href={link}>Отдельный кабинет ↗</a></details>}</div></header>
  {error&&!cached&&<p role="alert" className="remote-chat-error">{error}</p>}{actionUnknown&&<p role="status" className="remote-chat-error">Результат предыдущей команды не подтверждён. Повторные команды управления заблокированы; история и проверка доставки доступны.</p>}
  <div className="chat-scroll" ref={scroll}
   onScroll={event=>{setAway(awayRef.current=event.currentTarget.scrollHeight-event.currentTarget.scrollTop-event.currentTarget.clientHeight>120);if(scrolledUp(event.currentTarget))readOlder(event.currentTarget.scrollTop);}}
   onWheel={event=>{if(event.deltaY<0&&event.currentTarget.scrollTop===0)readOlder();}}>
   {latest&&currentTranscript?.nextCursor&&<button type="button" className="quiet-button" disabled={loadingMore} onClick={()=>readOlder()}>Загрузить более ранние события</button>}{cached&&copyTime!==undefined&&<p role="status" className="cached-view-notice">{storedCopyLabel(copyTime)}</p>}{(!currentView || currentView.details.historyUnavailable && !freshHistory) && <ChatRead failure={currentView ? "История недоступна." : undefined} retry={refresh}/>}<HistoryRoleWarning count={currentTranscript?.unknownRoleCount}/>{transcriptError&&currentView&&!cached&&!currentView.details.historyUnavailable&&<ChatRead failure="Не удалось прочитать историю." retry={refresh}/>}{turnRows(displayMessages,groupWork).map(({message:m,attribution,visualRole,elapsedMs},i)=>{const body=renderMessage?renderMessage(m,elapsedMs):<div className="message-body"><pre>{m.text??payloadText(m.parts.map(part=>part.input??part.output).find(value=>value!==undefined)??'')??''}</pre></div>;if(body==null)return null;return <article className={`message ${visualRole}`} key={m.id??i} data-event-id={m.id} data-turn-id={m.turnId} {...readingMarker(m)}><div className="message-meta" tabIndex={0}><strong>{attribution}</strong>{m.timestamp&&<time>{new Date(m.timestamp).toLocaleTimeString([],{hour:'2-digit',minute:'2-digit'})}</time>}</div>{body}</article>;})}{!latest&&currentTranscript?.nextCursor&&<button type="button" className="quiet-button" disabled={loadingMore} onClick={()=>void readTranscript(currentTranscript.nextCursor??undefined)}>{loadingMore?'Загружаю…':'Загрузить следующую страницу истории'}</button>}</div>
  {currentTranscript && freshHistory && session && <QuotaStopLine proof={currentTranscript.quotaStop} status={session.status} held={session.meta?.humanStopHeld}
    timestamps={[...displayMessages.map(row=>row.message.timestamp),...(currentView?.details.messages??[]).map(message=>message.timestamp)]}
    pending={sending || !!action || actionUnknown || entries.some(entry => entry.createdAt >= (currentTranscript.quotaStop?.observedAtMs ?? 0))}/>}
  <div className="composer-stack"><SessionQuestions target={{hostId:captured.hostId,harness:captured.harness,sessionId:captured.nativeSessionId}}/>{captured.harness==='zcode'&&<QueueProcessingControl target={{hostId:captured.hostId,harness:captured.harness,sessionId:captured.nativeSessionId}} readState={readSessionQueueProcessing} resume={submitSessionQueueProcessing}/>}{projection.pending.map(entry=><article className={`composer-outbox-entry status-${entry.status}`} key={entry.inputId}><div className="composer-outbox-meta"><span>{outboxStatusLabel(entry.status)}</span>{entry.status==='unknown'&&<button type="button" onClick={()=>void check(entry)}>Проверить доставку</button>}</div><div className="composer-outbox-text">{entry.text}</div>{entry.error&&<small>{entry.error}</small>}</article>)}
  {away&&<button type="button" className="scroll-latest" aria-label="К последним сообщениям" onClick={()=>scroll.current?.scrollTo(0,scroll.current.scrollHeight)}>↓</button>}
  {readOnly&&!cached&&!currentView?.details.historyUnavailable&&<p className="chat-notice">Здесь доступно только чтение. Откройте чат на исходной машине.</p>}
  {available&&<form className="composer" onSubmit={e=>e.preventDefault()}><div className="composer-left"><select aria-label="Режим отправки" value={mode} onChange={e=>setMode(e.target.value as DeliveryMode)}><option value="queue">После ответа</option><option value="steer">В текущий ход</option></select></div><textarea aria-label="Сообщение удалённой сессии" placeholder={readOnly?'История доступна только для чтения':available?'Работайте с агентом':'Подключаю выбранную сессию…'} value={text} disabled={!available} onChange={e=>setText(e.target.value)} onKeyDown={e=>{if(isComposerSubmitShortcut(e)){e.preventDefault();void submit();}}}/><VoiceComposerControl key={key} sessionKey={key} disabled={!available||sending} onTranscript={transcript=>setText(current=>current?`${current}${current.endsWith('\n')?'':'\n'}${transcript}`:transcript)}/><ComposerSendControl disabled={!available||!text.trim()} busy={sending} onSend={nextMode=>{if(nextMode)setMode(nextMode);void submit(nextMode??mode);}} title={mode==='queue'?'Отправить после ответа агента':'Передать в текущий ход агента'}/></form>}</div>
 </section>;
}
