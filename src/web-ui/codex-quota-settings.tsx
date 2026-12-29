import React from "react";
type Policy={enabled:boolean;minRemainingPercent:number;onUnknown:"block"|"allow"};
type State={policy:Policy;revision:string;decision:{allowed:boolean;reason:string;remainingPercent:number|null;checkedAt:string;windows:Array<{name:string;remainingPercent:number}>};lastDenial?:{operation:string;decision:{checkedAt:string;reason:string}}};
export function CodexQuotaSettings(){
 const [state,setState]=React.useState<State|null>(null),[draft,setDraft]=React.useState<Policy|null>(null),[busy,setBusy]=React.useState(false),[error,setError]=React.useState(""),[saved,setSaved]=React.useState(false);
 const load=React.useCallback(async()=>{setBusy(true);setError("");try{const r=await fetch("/api/codex-quota-guard");if(!r.ok)throw Error("Не удалось прочитать защиту квоты");const v=await r.json() as State;setState(v);setDraft(v.policy);}catch(e){setError((e as Error).message);}finally{setBusy(false);}},[]);
 React.useEffect(()=>{void load();},[load]);
 const save=async()=>{if(!draft||!state)return;setBusy(true);setError("");setSaved(false);try{const r=await fetch("/api/codex-quota-guard",{method:"PUT",headers:{"Content-Type":"application/json"},body:JSON.stringify({policy:draft,revision:state.revision})});const v=await r.json();if(!r.ok)throw Error(v.error||"Не удалось сохранить");setState(v);setDraft(v.policy);setSaved(true);}catch(e){setError((e as Error).message);}finally{setBusy(false);}};
  return <details className="card qp-details" aria-label="Защита запаса">
   <summary className="section-title">Настройка защиты запаса</summary>
   <p>Не начинать новые дела, если осталось меньше выбранного запаса.</p>
   {state&&<p role="status">{state.decision.allowed?"Новые дела можно начинать":"Новые дела пока не начинаются"}. Осталось: <strong>{state.decision.remainingPercent===null?"неизвестно":state.decision.remainingPercent+"%"}</strong>.</p>}
  {draft&&<fieldset disabled={busy} style={{border:0,padding:0,display:"grid",gap:12}}>
   <label><input type="checkbox" checked={draft.enabled} onChange={e=>{setDraft({...draft,enabled:e.target.checked});setSaved(false);}}/> Включить защиту</label>
    <label className="field">Оставлять не меньше, % <input aria-label="Минимальный остаток Codex" type="number" min={0} max={100} step={1} value={draft.minRemainingPercent} onChange={e=>{setDraft({...draft,minRemainingPercent:Number(e.target.value)});setSaved(false);}}/></label>
    <label className="field">Если остаток неизвестен <select value={draft.onUnknown} onChange={e=>{setDraft({...draft,onUnknown:e.target.value as Policy["onUnknown"]});setSaved(false);}}><option value="block">Не начинать дела</option><option value="allow">Разрешить начинать</option></select></label>
    {(!draft.enabled||draft.onUnknown==="allow")&&<p role="note">Так можно потратить резерв.</p>}
    <div><button type="button" className="btn main" onClick={()=>void save()}>Сохранить</button> <button type="button" className="btn" onClick={()=>void load()}>Обновить остаток</button></div>
  </fieldset>}
  {busy&&<p role="status">Проверяю квоту…</p>}{saved&&<p role="status">Настройка сохранена и действует без перезапуска.</p>}{error&&<p role="alert">{error}</p>}
   <div className="qp-muted">{state?.lastDenial&&<small>Последний отказ: {state.lastDenial.operation}, {state.lastDenial.decision.reason}.</small>}</div>
  </details>;
}
