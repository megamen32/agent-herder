import { SessionLink, type SessionLinkData } from "./session-link.js";
import * as React from 'react';
import './native-permission.css';
import type { HarnessPermissionState } from '../types/index.js';

export type NativePermissionTarget={hostId:string;harness:string;sessionId:string;requestId:string;detailHash:string};
export type NativePermissionResponse='allow'|'deny';
type Approval={state:'sent'|'unknown'|'not_attempted';response?:NativePermissionResponse;error?:string};
const targetKey=(target:Omit<NativePermissionTarget,'detailHash'>)=>JSON.stringify([target.hostId,target.harness,target.sessionId,target.requestId]);
const legacyTargetKey=(target:NativePermissionTarget)=>JSON.stringify([target.harness,target.sessionId,target.requestId]);

export type NativePermissionActionability='actionable'|'unsupported'|'stale'|'unavailable';
type NativePermissionActionTarget=Omit<NativePermissionTarget,'hostId'|'detailHash'>&{hostId?:string};
type ReadonlyPermissionTarget={hostId:string;harness:string;sessionId:string};
export type ReadonlyPermissionModeRead={available:boolean;permissionState?:Omit<HarnessPermissionState,'target'>&{target:ReadonlyPermissionTarget;pendingCount:number};reason?:string};
export function decodeReadonlyPermissionMode(raw:unknown,target:ReadonlyPermissionTarget):ReadonlyPermissionModeRead{
 const value=raw as {available?:unknown;permissionState?:unknown;reason?:unknown}|undefined;
 const unavailable=():ReadonlyPermissionModeRead=>({available:false,reason:typeof value?.reason==='string'?value.reason:'Нативное состояние разрешений недоступно.'});
 if(value?.available!==true||!value.permissionState||typeof value.permissionState!=='object'||Array.isArray(value.permissionState))return unavailable();
 const state=value.permissionState as {target?:ReadonlyPermissionTarget;scope?:unknown;currentMode?:unknown;canSetMode?:unknown;pendingCount?:unknown;observedAt?:unknown;pendingRequests?:unknown;supportedModes?:unknown};
 if(state.target?.hostId!==target.hostId||state.target?.harness!==target.harness||state.target?.sessionId!==target.sessionId
  ||state.scope!=='session'||state.canSetMode!==false||typeof state.pendingCount!=='number'||!Number.isSafeInteger(state.pendingCount)||state.pendingCount<0
  ||typeof state.observedAt!=='string'||!Number.isFinite(Date.parse(state.observedAt))
  ||state.pendingRequests!==undefined||state.supportedModes!==undefined
  ||(state.currentMode!==undefined&&(typeof state.currentMode!=='string'||!/^[A-Za-z0-9_-]{1,64}$/.test(state.currentMode))))return unavailable();
 return{available:true,permissionState:{target,scope:'session',canSetMode:false,pendingRequests:[],pendingCount:state.pendingCount,
   supportedModes:[],observedAt:state.observedAt,...(typeof state.currentMode==='string'?{currentMode:state.currentMode}:{})}};
}

export function ReadonlyPermissionModeFacts({state}:{state:NonNullable<ReadonlyPermissionModeRead['permissionState']>}) {
 return <div className="permission-mode-facts"><span>Текущий режим</span><strong>{state.currentMode||'не сообщён средой'}</strong><span>Область</span><strong>{state.scope}</strong><span>Ожидают решения</span><strong>{state.pendingCount}</strong></div>;
}

type PermissionDetail={toolName?:string;reason?:string;command?:string;resources?:string[]};
function validDetailHash(hash:unknown):hash is string{return typeof hash==='string'&&/^[0-9a-f]{64}$/.test(hash);}
function displayedDetail(state:unknown):{detail:PermissionDetail;detailHash:string}|undefined{
  if(!state||typeof state!=='object'||Array.isArray(state))return undefined;
  const value=state as {detail?:unknown;detailHash?:unknown};
  if(!value.detail||typeof value.detail!=='object'||Array.isArray(value.detail)||!validDetailHash(value.detailHash))return undefined;
  const detail=value.detail as Record<string,unknown>;
  const limits:Record<string,number>={toolName:256,reason:4096,command:8192};
  const textValid=(text:unknown,max:number):text is string=>typeof text==='string'&&new TextEncoder().encode(text).length<=max&&!/[\x00-\x08\x0b-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069]/u.test(text);
  if(Object.entries(detail).some(([key,text])=>key==='resources'?
    !Array.isArray(text)||text.length>64||text.some(v=>!textValid(v,8192))||text.reduce((n,v)=>n+new TextEncoder().encode(v).length,0)>8192
    :!Object.hasOwn(limits,key)||!textValid(text,limits[key])))return undefined;
  if(!Object.values(detail).some(text=>typeof text==='string'?Boolean(text.trim()):Array.isArray(text)&&text.some(v=>typeof v==='string'&&v.trim())))return undefined;
  return {detail:detail as PermissionDetail,detailHash:value.detailHash};
}
function shortText(text:string,limit=120):string{
  const chars=Array.from(text);return chars.length<=limit?text:chars.slice(0,limit).join('')+'…';
}
function previewTruncated(detail:PermissionDetail):boolean{
  return [detail.toolName,detail.reason,detail.command,detail.resources&&JSON.stringify(detail.resources)]
    .some(text=>typeof text==='string'&&Array.from(text).length>120);
}


export function nativePermissionProgress(state:unknown,target:ReadonlyPermissionTarget):{pendingCount:number;position?:number}|undefined{
  if(!state||typeof state!=='object'||Array.isArray(state)||!target.hostId)return undefined;
  const value=state as {target?:ReadonlyPermissionTarget;state?:unknown;permissionId?:unknown;pendingCount?:unknown;position?:unknown};
  if(value.target?.hostId!==target.hostId||value.target?.harness!==target.harness||value.target?.sessionId!==target.sessionId)return undefined;
  if(typeof value.pendingCount!=='number'||!Number.isSafeInteger(value.pendingCount)||value.pendingCount<0||value.pendingCount>0xffffffff)return undefined;
  if(value.state==='actionable'){
    if(typeof value.position!=='number'||!Number.isSafeInteger(value.position)||value.position<1||value.position>value.pendingCount||typeof value.permissionId!=='string'||!value.permissionId)return undefined;
    return {pendingCount:value.pendingCount,position:value.position};
  }
  if(!['stale','unknown','unsupported','unavailable','not_attempted'].includes(String(value.state))||value.position!==undefined)return undefined;
  return {pendingCount:value.pendingCount};
}
export function nativePermissionActionability(state:unknown,target:NativePermissionActionTarget):NativePermissionActionability{
  if(!target.hostId||!state||typeof state!=='object'||Array.isArray(state))return 'unavailable';
  const snapshot=state as {target?:ReadonlyPermissionTarget;permissionId?:unknown;state?:unknown;canSetMode?:unknown;pendingCount?:unknown;position?:unknown;pendingRequests?:unknown};
  if(snapshot.target?.hostId!==target.hostId||snapshot.target?.harness!==target.harness||snapshot.target?.sessionId!==target.sessionId)return 'stale';
  if(snapshot.pendingCount!==undefined&&snapshot.state===undefined)return snapshot.canSetMode===false&&snapshot.pendingRequests===undefined&&typeof snapshot.pendingCount==='number'&&Number.isSafeInteger(snapshot.pendingCount)&&snapshot.pendingCount>=0?'unsupported':'unavailable';
  if(snapshot.permissionId!==target.requestId)return 'stale';
  if(snapshot.state==='actionable'&&(snapshot.pendingCount!==undefined||snapshot.position!==undefined)&&!nativePermissionProgress(state,{hostId:target.hostId,harness:target.harness,sessionId:target.sessionId}))return 'unavailable';
  return snapshot.state==='actionable'?(displayedDetail(state)?'actionable':'unavailable'):snapshot.state==='unsupported'?'unsupported':snapshot.state==='stale'||snapshot.state==='request_gone'?'stale':'unavailable';
}

/** The special selected-session read never chooses among multiple requests. */
export function nativePermissionRequestId(state:unknown,target:ReadonlyPermissionTarget):string|undefined{
  if(!state||typeof state!=='object'||Array.isArray(state)||!target.hostId)return undefined;
  const value=state as {target?:ReadonlyPermissionTarget;permissionId?:unknown;state?:unknown;pendingCount?:unknown;position?:unknown};
  if(value.target?.hostId!==target.hostId||value.target?.harness!==target.harness||value.target?.sessionId!==target.sessionId||value.state!=='actionable'||!displayedDetail(state)||((value.pendingCount!==undefined||value.position!==undefined)&&!nativePermissionProgress(state,target)))return undefined;
  return typeof value.permissionId==='string'&&/^[A-Za-z0-9_-]{1,512}$/.test(value.permissionId)?value.permissionId:undefined;
}

/** One explicit click answers one exact request. An unknown outcome is not replayed. */
export function createNativePermissionApproval(fetcher:typeof fetch=fetch,storage?:Pick<Storage,'getItem'|'setItem'>){
  const attempts=new Map<string,Promise<Approval>>();
  return (target:NativePermissionTarget,decision:NativePermissionResponse='allow'):Promise<Approval>=>{
    if(!validDetailHash(target.detailHash))return Promise.resolve({state:'unknown',error:'Нет точного описания запроса.'});
    const key=targetKey(target),prior=attempts.get(key);
    if(prior)return prior;
    let saved:string|null=null,legacy=false;
    try{saved=storage?.getItem('agent-herder.permission.'+key)??null;
      // Older clients did not include hostId. Treat any legacy entry as an
      // ambiguous prior attempt and block replay; it cannot establish a fresh
      // result for this exact host.
      if(saved===null){saved=storage?.getItem('agent-herder.permission.'+legacyTargetKey(target))??null;legacy=saved!==null;}
    }catch{/* Storage may be disabled. */}
    if(saved){
      if(legacy)return Promise.resolve({state:'unknown',error:'Старый результат не привязан к точному хосту. Обновите запрос; повторная отправка не выполняется.'});
      const previousResponse=saved==='gone:allow'?'allow':saved==='gone:deny'?'deny':undefined;
      return Promise.resolve({state:previousResponse?'sent':'unknown',...(previousResponse?{response:previousResponse}:{}),error:!previousResponse?'Этот запрос уже отправлялся. Обновите состояние; повторная отправка не выполняется.':undefined});
    }
    try{storage?.setItem('agent-herder.permission.'+key,'unknown');}catch{/* In-memory fence still prevents duplicate clicks. */}
    const operation=(async():Promise<Approval>=>{
      try{
        const httpResponse=await fetcher(`/api/sessions/${encodeURIComponent(target.harness)}/${encodeURIComponent(target.sessionId)}/permissions/${encodeURIComponent(target.requestId)}`,{
          method:'POST',headers:{'Content-Type':'application/json'},
          body:JSON.stringify({hostId:target.hostId,response:decision,remember:false,detailHash:target.detailHash}),
        });
        const result=await httpResponse.json() as {ok?:boolean;error?:string;state?:string;target?:ReadonlyPermissionTarget;permissionId?:string;response?:string;detailHash?:string;nonRetryable?:boolean};
        const exact=result.permissionId===target.requestId&&result.target?.hostId===target.hostId&&result.target?.harness===target.harness&&result.target?.sessionId===target.sessionId&&result.response===decision;
        if(httpResponse.ok&&exact&&result.state==='detail_changed'&&result.ok===false&&result.nonRetryable===false&&result.detailHash===target.detailHash){
          attempts.delete(key);try{storage?.setItem('agent-herder.permission.'+key,'');}catch{/* Fail safely if storage still retains an attempt. */}
          return {state:'not_attempted',response:decision,error:'Описание запроса изменилось; ответ не отправлен. Проверьте новое описание.'};
        }
        if(!httpResponse.ok||result.ok!==true||result.state!=='request_gone'||result.detailHash!==target.detailHash||result.response!==decision||result.permissionId!==target.requestId||result.target?.hostId!==target.hostId||result.target?.harness!==target.harness||result.target?.sessionId!==target.sessionId)return {state:'unknown',response:decision,error:result.error||'Ответ на разрешение не подтверждён. Обновите состояние запроса.'};
        try{storage?.setItem('agent-herder.permission.'+key,`gone:${decision}`);}catch{/* The in-memory result is retained. */}
        return {state:'sent',response:decision};
      }catch{return {state:'unknown',response:decision,error:'Ответ не получен. Обновите состояние; запрос не будет отправлен повторно.'};}
    })();
    attempts.set(key,operation);
    return operation;
  };
}

let approve:ReturnType<typeof createNativePermissionApproval>|undefined;
function approveOnce(target:NativePermissionTarget,response:NativePermissionResponse){
  if(!approve){let storage:Storage|undefined;try{storage=window.sessionStorage;}catch{/* Optional browser storage. */}approve=createNativePermissionApproval(fetch,storage);}
  return approve(target,response);
}

export function NativePermissionStrip({session,onRefresh}:{session:{id:string;harness:string;hostId?:string;link?:SessionLinkData;permissionDetails?:{id:string;toolName?:string;description:string;details?:string};meta?:Record<string,unknown>};onRefresh:()=>void}){
  const [expanded,setExpanded]=React.useState(false);
  const [attempts,setAttempts]=React.useState<Record<string,{requestId:string;detailHash:string;result?:Approval}>>({});
  const [permissionState,setPermissionState]=React.useState<unknown>(null),[checking,setChecking]=React.useState(true),[readError,setReadError]=React.useState<string>();
  const live=React.useRef(true);
  React.useEffect(()=>{live.current=true;return()=>{live.current=false;};},[]);
  const permission=session.permissionDetails;
  const seq=React.useRef(0);
  const refreshPermissionState=React.useCallback(async()=>{
    const request=++seq.current;
    setChecking(true);setReadError(undefined);setPermissionState(null);
    if(!session.hostId){setChecking(false);return;}
    try{
      const prefix=`/api/sessions/${encodeURIComponent(session.harness)}/${encodeURIComponent(session.id)}`;
      const path=permission?.id?`${prefix}/permissions/${encodeURIComponent(permission.id)}`:`${prefix}/permissions-actionable`;
      const response=await fetch(`${path}?hostId=${encodeURIComponent(session.hostId)}`,{cache:'no-store'});
      const body=await response.json() as {state?:string;reason?:string;error?:string};
      if(!live.current||request!==seq.current)return;
      if(!response.ok)throw new Error(body.error||body.reason||'Нативная проверка разрешения недоступна.');
      setPermissionState(body);
    }catch(error){if(live.current&&request===seq.current)setReadError(error instanceof Error?error.message:'Нативная проверка разрешения недоступна.');}
    finally{if(live.current&&request===seq.current)setChecking(false);}
  },[session.harness,session.hostId,session.id,permission?.id]);
  React.useEffect(()=>{void refreshPermissionState();return()=>{seq.current++;};},[refreshPermissionState]);
  const evidence=permissionState as {target?:ReadonlyPermissionTarget;permissionId?:unknown;state?:unknown}|null;
  const exactTarget=evidence?.target?.hostId===session.hostId&&evidence?.target?.harness===session.harness&&evidence?.target?.sessionId===session.id;
  const requestId=permission?.id||(session.hostId?nativePermissionRequestId(permissionState,{hostId:session.hostId,harness:session.harness,sessionId:session.id}):undefined);
  const detail=exactTarget&&requestId&&evidence?.permissionId===requestId?displayedDetail(permissionState):undefined;
  const detailRevision=React.useRef({hash:detail?.detailHash,revision:0});
  if(detailRevision.current.hash!==detail?.detailHash)detailRevision.current={hash:detail?.detailHash,revision:detailRevision.current.revision+1};
  const [inspectedRevision,setInspectedRevision]=React.useState<number>();
  const needsInspection=Boolean(detail&&previewTruncated(detail.detail));
  const canAllow=Boolean(detail&&(!needsInspection||expanded&&inspectedRevision===detailRevision.current.revision));
  const openDetails=()=>{setExpanded(true);setInspectedRevision(detailRevision.current.revision);};
  const toggleDetails=()=>{if(expanded){setExpanded(false);setInspectedRevision(undefined);}else openDetails();};
  const selectedTarget=requestId&&session.hostId&&detail?{hostId:session.hostId,harness:session.harness,sessionId:session.id,requestId,detailHash:detail.detailHash}:undefined;
  const selectedKey=requestId&&session.hostId?targetKey({hostId:session.hostId,harness:session.harness,sessionId:session.id,requestId}):undefined;
  const selectedKeyRef=React.useRef(selectedKey);selectedKeyRef.current=selectedKey;
  const retained=selectedKey?attempts[selectedKey]:Object.values(attempts).at(-1);
  const attempt=selectedTarget&&retained?.result?.state==='not_attempted'&&retained.detailHash!==selectedTarget.detailHash?undefined:retained;
  const result=attempt?.result;
  const sending=Boolean(attempt&&!result);
  const progress=session.hostId?nativePermissionProgress(permissionState,{hostId:session.hostId,harness:session.harness,sessionId:session.id}):undefined;
  const position=progress?.position!==undefined&&requestId===evidence?.permissionId?progress.position:undefined;
  const actionability=requestId?nativePermissionActionability(permissionState,{harness:session.harness,sessionId:session.id,requestId,hostId:session.hostId}):exactTarget&&evidence?.state==='unsupported'?'unsupported':'unavailable';
  const actionabilityText=checking?'Проверяю точный запрос…':actionability==='unsupported'
    ?'Ответьте в нативном окне: эта среда не подтверждает возможность однократного ответа.'
    :actionability==='stale'?'Нативный запрос больше не ожидает ответа или его точная сессия изменилась.'
      :actionability==='unavailable'?(readError||'Не удалось подтвердить точный запрос. Ответьте в нативном окне.'):'Однократное разрешение выбранного запроса. Постоянные права не меняются.';
  const respond=async(response:NativePermissionResponse)=>{
    if(!selectedTarget||!selectedKey||actionability!=='actionable'||checking||attempt||response==='allow'&&!canAllow)return;
    const capturedKey=selectedKey,capturedTarget=selectedTarget;
    setAttempts(previous=>({...previous,[capturedKey]:{requestId:capturedTarget.requestId,detailHash:capturedTarget.detailHash}}));
    const outcome=await approveOnce(capturedTarget,response);
    if(!live.current)return;
    setAttempts(previous=>({...previous,[capturedKey]:{requestId:capturedTarget.requestId,detailHash:capturedTarget.detailHash,result:outcome}}));
    // A late result for A belongs only to A. Never reset an already selected B.
    if(selectedKeyRef.current===capturedKey||selectedKeyRef.current===undefined){void refreshPermissionState();onRefresh();}
  };
  return <div className="native-permission-strip" role="region" aria-label="Запрос разрешения">
    <div className="native-permission-row">
      <button type="button" className="native-permission-toggle" aria-expanded={expanded} onClick={toggleDetails}><span aria-hidden="true">{expanded?'▾':'▸'}</span> Нужно разрешение</button>
      {progress&&<span title="Порядок среды; всего ожидают, включая запросы только в нативном окне">{position!==undefined?`Запрос ${position} из ${progress.pendingCount}`:`Всего ожидают: ${progress.pendingCount}`}</span>}
      {detail&&<span className="native-permission-tool">
        {detail.detail.toolName&&<span>{shortText(detail.detail.toolName)}</span>}
        {detail.detail.command&&<code style={{whiteSpace:'pre-wrap'}}>{shortText(detail.detail.command)}</code>}
        {detail.detail.resources&&<code aria-label="Точные ресурсы" style={{whiteSpace:'pre-wrap'}}>{shortText(JSON.stringify(detail.detail.resources))}</code>}
        {detail.detail.reason&&<span>{shortText(detail.detail.reason)}</span>}
      </span>}
      {actionability==='actionable'&&!checking&&!result&&<>
      {canAllow?<button type="button" className="native-permission-allow" disabled={sending} onClick={()=>void respond('allow')}>{sending?'Отправляю…':'Разрешить'}</button>
        :<button type="button" className="native-permission-refresh" disabled={sending} onClick={openDetails}>Показать полное описание перед разрешением</button>}
      <button type="button" className="native-permission-deny" disabled={sending} onClick={()=>void respond('deny')}>{sending?'Отправляю…':'Запретить'}</button></>}
      {!checking&&actionability!=='actionable'&&(!result||(actionability==='unsupported'&&Boolean(progress?.pendingCount)))&&<span role="status">{actionability==='stale'?'Проверьте нативный запрос':'Ответьте в нативном окне'}</span>}
      {result&&<span role="status">{!requestId&&attempt?.requestId?`Запрос ${attempt.requestId}: `:''}{result.state==='sent'?'Ответ принят; запрос больше не ожидает ответа':result.state==='not_attempted'?'Описание изменилось; ответ не отправлен':'Исход не подтверждён; повтор не выполняется'}</span>}
      {((result?.state==='unknown'||result?.state==='not_attempted')||actionability!=='actionable')&&<button type="button" className="native-permission-refresh" disabled={checking} onClick={()=>{void refreshPermissionState();onRefresh();}}>{checking?'Читаю…':'Обновить'}</button>}
    </div>
    {expanded&&<div className="native-permission-details">
      <p role={actionability==='actionable'?'note':'status'}>{actionabilityText}</p>
      {detail&&<>{detail.detail.toolName&&<p>Инструмент: {detail.detail.toolName}</p>}{detail.detail.reason&&<pre style={{whiteSpace:'pre-wrap',overflowWrap:'anywhere'}}>{detail.detail.reason}</pre>}{detail.detail.command&&<pre style={{whiteSpace:'pre-wrap',overflowWrap:'anywhere'}}>{detail.detail.command}</pre>}{detail.detail.resources&&<pre aria-label="Точные ресурсы полностью" style={{whiteSpace:'pre-wrap',overflowWrap:'anywhere'}}>{JSON.stringify(detail.detail.resources,null,2)}</pre>}</>}
      <p>{session.hostId} · <SessionLink link={session.link}/><br/>Запрос: {requestId||'идентификатор недоступен'}{typeof session.meta?.activityObservedAt==='string'&&<><br/>Проверено: {session.meta.activityObservedAt}</>}</p>
      {result?.error&&<p role="status">{result.error}</p>}
    </div>}
  </div>;
}
