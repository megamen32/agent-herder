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

/** Whose account, as crates/herder-http/src/panel/account_names.rs tells its owner; nobody else gets an answer. */
export type AccountName = { id: string; title: string; name?: string | null; alias?: string | null; email?: string | null };
const nameStore: { accounts: readonly AccountName[]; at: number; tell: Set<() => void> } = { accounts: [], at: 0, tell: new Set() };
function readNames(again = false) {
  if (!again && Date.now() - nameStore.at < 180_000) return;
  nameStore.at = Date.now();
  void fetch("/api/account-names").then(async response => {
    const data = response.ok ? await response.json() as { accounts?: AccountName[] } : undefined;
    if (!Array.isArray(data?.accounts)) return;
    nameStore.accounts = data.accounts;
    nameStore.tell.forEach(tell => tell());
  }).catch(() => { /* The names of the board stay. */ });
}
export function useAccountNames(): readonly AccountName[] {
  React.useEffect(() => { readNames(); }, []);
  return React.useSyncExternalStore(tell => { nameStore.tell.add(tell); return () => nameStore.tell.delete(tell); }, () => nameStore.accounts, () => nameStore.accounts);
}
export const accountMail = (accounts: readonly AccountName[], id?: string): string | undefined => accounts.find(account => account.id === id)?.email || undefined;

/** E-mail of an account and the owner's own name for it. */
export function AccountOwner({ account, onSaved }: { account?: AccountName; onSaved: () => void }) {
  const [draft, setDraft] = React.useState<string>();
  const [error, setError] = React.useState("");
  if (!account) return null;
  const save = async (event: React.FormEvent) => {
    event.preventDefault();
    try {
      const response = await fetch("/api/account-names", { method: "PUT", headers: { "content-type": "application/json" }, body: JSON.stringify({ id: account.id, alias: draft ?? "" }) });
      if (!response.ok) throw new Error((await response.json().catch(() => undefined))?.error);
      setDraft(undefined); setError(""); readNames(true); onSaved();
    } catch (problem) {
      const text = problem instanceof Error ? problem.message : "";
      setError(/[а-яё]/i.test(text) ? text : "Имя не сохранилось. Попробуйте ещё раз.");
    }
  };
  return <div className="account-owner">
    <span className="qp-muted">{account.email ?? "Почта неизвестна"}</span>
    {draft === undefined ? <button type="button" className="quiet-button" onClick={() => setDraft(account.alias ?? "")}>{account.alias ? "Переименовать" : "Назвать"}</button>
      : <form onSubmit={event => void save(event)}>
        <input autoFocus value={draft} maxLength={40} placeholder={account.name ?? "Своё имя"} aria-label={`Своё имя аккаунта ${account.title}`} onChange={event => setDraft(event.target.value)} onKeyDown={event => { if (event.key === "Escape") setDraft(undefined); }} />
        <button type="submit" className="btn">Сохранить</button><button type="button" className="quiet-button" onClick={() => setDraft(undefined)}>Отмена</button>
      </form>}
    {error && <span role="alert">{error}</span>}
  </div>;
}
