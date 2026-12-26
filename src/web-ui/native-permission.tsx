import * as React from 'react';
import './native-permission.css';
import type { HarnessPermissionState } from '../types/index.js';

export type NativePermissionTarget={hostId:string;harness:string;sessionId:string;requestId:string};
export type NativePermissionResponse='allow'|'deny';
type Approval={state:'sent'|'unknown';response?:NativePermissionResponse;error?:string};
const targetKey=(target:NativePermissionTarget)=>JSON.stringify([target.hostId,target.harness,target.sessionId,target.requestId]);
const legacyTargetKey=(target:NativePermissionTarget)=>JSON.stringify([target.harness,target.sessionId,target.requestId]);

export type NativePermissionActionability='actionable'|'unsupported'|'stale'|'unavailable';
type NativePermissionActionTarget=Omit<NativePermissionTarget,'hostId'>&{hostId?:string};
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

export function nativePermissionActionability(state:unknown,target:NativePermissionActionTarget):NativePermissionActionability{
  if(!target.hostId||!state||typeof state!=='object'||Array.isArray(state))return 'unavailable';
  const snapshot=state as {target?:ReadonlyPermissionTarget;permissionId?:unknown;state?:unknown;canSetMode?:unknown;pendingCount?:unknown;pendingRequests?:unknown};
  if(snapshot.target?.hostId!==target.hostId||snapshot.target?.harness!==target.harness||snapshot.target?.sessionId!==target.sessionId)return 'stale';
  if(snapshot.pendingCount!==undefined)return snapshot.canSetMode===false&&snapshot.pendingRequests===undefined&&typeof snapshot.pendingCount==='number'&&Number.isSafeInteger(snapshot.pendingCount)&&snapshot.pendingCount>=0?'unsupported':'unavailable';
  if(snapshot.permissionId!==target.requestId)return 'stale';
  return snapshot.state==='actionable'?'actionable':snapshot.state==='unsupported'?'unsupported':snapshot.state==='stale'||snapshot.state==='request_gone'?'stale':'unavailable';
}

/** The special selected-session read never chooses among multiple requests. */
export function nativePermissionRequestId(state:unknown,target:ReadonlyPermissionTarget):string|undefined{
  if(!state||typeof state!=='object'||Array.isArray(state)||!target.hostId)return undefined;
  const value=state as {target?:ReadonlyPermissionTarget;permissionId?:unknown;state?:unknown};
  if(value.target?.hostId!==target.hostId||value.target?.harness!==target.harness||value.target?.sessionId!==target.sessionId||value.state!=='actionable')return undefined;
  return typeof value.permissionId==='string'&&/^[A-Za-z0-9_-]{1,512}$/.test(value.permissionId)?value.permissionId:undefined;
}

/** One explicit click answers one exact request. An unknown outcome is not replayed. */
export function createNativePermissionApproval(fetcher:typeof fetch=fetch,storage?:Pick<Storage,'getItem'|'setItem'>){
  const attempts=new Map<string,Promise<Approval>>();
  return (target:NativePermissionTarget,decision:NativePermissionResponse='allow'):Promise<Approval>=>{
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
          body:JSON.stringify({hostId:target.hostId,response:decision,remember:false}),
        });
        const result=await httpResponse.json() as {ok?:boolean;error?:string;state?:string;target?:ReadonlyPermissionTarget;permissionId?:string;response?:string};
        if(!httpResponse.ok||result.ok!==true||result.state!=='request_gone'||result.response!==decision||result.permissionId!==target.requestId||result.target?.hostId!==target.hostId||result.target?.harness!==target.harness||result.target?.sessionId!==target.sessionId)return {state:'unknown',response:decision,error:result.error||'Ответ на разрешение не подтверждён. Обновите состояние запроса.'};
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

export function NativePermissionStrip({session,onRefresh}:{session:{id:string;harness:string;hostId?:string;permissionDetails?:{id:string;toolName?:string;description:string;details?:string};meta?:Record<string,unknown>};onRefresh:()=>void}){
  const [expanded,setExpanded]=React.useState(false);
  const [attempts,setAttempts]=React.useState<Record<string,{requestId:string;result?:Approval}>>({});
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
  const selectedTarget=requestId&&session.hostId?{hostId:session.hostId,harness:session.harness,sessionId:session.id,requestId}:undefined;
  const selectedKey=selectedTarget?targetKey(selectedTarget):undefined;
  const selectedKeyRef=React.useRef(selectedKey);selectedKeyRef.current=selectedKey;
  const attempt=selectedKey?attempts[selectedKey]:Object.values(attempts).at(-1);
  const result=attempt?.result;
  const sending=Boolean(attempt&&!result);
  const actionability=requestId?nativePermissionActionability(permissionState,{harness:session.harness,sessionId:session.id,requestId,hostId:session.hostId}):exactTarget&&evidence?.state==='unsupported'?'unsupported':'unavailable';
  const actionabilityText=checking?'Проверяю точный запрос…':actionability==='unsupported'
    ?'Ответьте в нативном окне: эта среда не подтверждает возможность однократного ответа.'
    :actionability==='stale'?'Нативный запрос больше не ожидает ответа или его точная сессия изменилась.'
      :actionability==='unavailable'?(readError||'Не удалось подтвердить точный запрос. Ответьте в нативном окне.'):'Однократное разрешение выбранного запроса. Постоянные права не меняются.';
  const respond=async(response:NativePermissionResponse)=>{
    if(!selectedTarget||!selectedKey||actionability!=='actionable'||checking||attempt)return;
    const capturedKey=selectedKey,capturedTarget=selectedTarget;
    setAttempts(previous=>({...previous,[capturedKey]:{requestId:capturedTarget.requestId}}));
    const outcome=await approveOnce(capturedTarget,response);
    if(!live.current)return;
    setAttempts(previous=>({...previous,[capturedKey]:{requestId:capturedTarget.requestId,result:outcome}}));
    // A late result for A belongs only to A. Never reset an already selected B.
    if(selectedKeyRef.current===capturedKey||selectedKeyRef.current===undefined){void refreshPermissionState();onRefresh();}
  };
  return <div className="native-permission-strip" role="region" aria-label="Запрос разрешения">
    <div className="native-permission-row">
      <button type="button" className="native-permission-toggle" aria-expanded={expanded} onClick={()=>setExpanded(!expanded)}><span aria-hidden="true">{expanded?'▾':'▸'}</span> Нужно разрешение</button>
      <span className="native-permission-tool" title={permission?.toolName}>{permission?.toolName?.split('__').at(-1)}</span>
      {actionability==='actionable'&&!checking&&!result&&<><button type="button" className="native-permission-allow" disabled={sending} onClick={()=>void respond('allow')}>{sending?'Отправляю…':'Разрешить'}</button>
      <button type="button" className="native-permission-deny" disabled={sending} onClick={()=>void respond('deny')}>{sending?'Отправляю…':'Запретить'}</button></>}
      {!checking&&!result&&actionability!=='actionable'&&<span role="status">{actionability==='stale'?'Проверьте нативный запрос':'Ответьте в нативном окне'}</span>}
      {result&&<span role="status">{!requestId&&attempt?.requestId?`Запрос ${attempt.requestId}: `:''}{result.state==='sent'?'Ответ принят; запрос больше не ожидает ответа':'Исход не подтверждён; повтор не выполняется'}</span>}
      {(result?.state==='unknown'||actionability!=='actionable')&&<button type="button" className="native-permission-refresh" disabled={checking} onClick={()=>{void refreshPermissionState();onRefresh();}}>{checking?'Читаю…':'Обновить'}</button>}
    </div>
    {expanded&&<div className="native-permission-details">
      <p role={actionability==='actionable'?'note':'status'}>{actionabilityText}</p>
      {permission?.toolName&&<p>Инструмент: {permission.toolName}</p>}
      {permission?.description&&<p>{permission.description}</p>}
      <p>{session.hostId} · {session.harness} · {session.id}<br/>Запрос: {requestId||'идентификатор недоступен'}{typeof session.meta?.activityObservedAt==='string'&&<><br/>Проверено: {session.meta.activityObservedAt}</>}</p>
      {result?.error&&<p role="status">{result.error}</p>}
    </div>}
  </div>;
}
