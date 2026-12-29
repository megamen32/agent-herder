import {useEffect,useMemo,useRef,useState,type FormEvent} from 'react';
import type {FleetHost,FleetSession,FleetHarness,FleetCreateReceipt} from '../../mesh/fleet-contract.js';
import {createFleetClient,FleetClientError,type FleetClient} from './client.js';
import './fleet.css';
import {FleetBrowserIntent,type FleetIntent} from './intent.js';
import type {MeshAddress,MeshSession} from '../../mesh/protocol.js';
export interface InventorySession extends MeshSession {parentAddress?:MeshAddress}
export interface SessionInventoryPage {hostId:string;sessions:InventorySession[];nextCursor:string|null;observedAt:string|null;warming:boolean;partial:boolean;total:number;/** True when this page was served from the durable cache while one fresh read runs in the background. */stale?:boolean}
import {fleetSessionLink} from './session-link.js';
import {machineName,machineStatus,machineReason,machineChatCounts,sessionWhen} from './machine-labels.js';
import {fleetSessionStatus} from './session-labels.js';
import {failedSessionSnapshot,type FleetSessionSnapshot} from './session-snapshot.js';
import {activeActivityIndex,activeGoal,type ActiveActivityRow} from '../active-activity.js';
// Public machine catalog only: no cached health or creation capability is trusted.
// The authenticated, scope-keyed /hosts response replaces these entries after its background check.
const fleetCatalog:FleetHost[]=[
 {hostId:'roomhacker-server-100',label:'Сервер 100',uiUrl:'https://agent.bezrabotnyi.com',state:'stale',fetchedAt:null,expiresAt:null,generation:null,createHarnesses:[]},
 {hostId:'server-44',label:'Сервер 44',uiUrl:'https://agent44.bezrabotnyi.com',state:'stale',fetchedAt:null,expiresAt:null,generation:null,createHarnesses:[]},
 {hostId:'roomhacker-server-88',label:'Сервер 88',uiUrl:'https://agent88.bezrabotnyi.com',state:'stale',fetchedAt:null,expiresAt:null,generation:null,createHarnesses:[]},
 {hostId:'mac-mini-2012.lan',label:'Mac Mini',uiUrl:'https://agent-mac-mini.bezrabotnyi.com',state:'stale',fetchedAt:null,expiresAt:null,generation:null,createHarnesses:[]},
 {hostId:'MacBook-Pro-User.local',label:'Mac M1',uiUrl:'https://agent-mac-m1.bezrabotnyi.com',state:'stale',fetchedAt:null,expiresAt:null,generation:null,createHarnesses:[]},
];
/** Which agents did not hand over their chats, by machine; empty when all did. */
export const silentAgents=(hosts:readonly FleetHost[])=>hosts.filter(h=>h.unavailableInstances?.length).map(h=>`${machineName(h)}: ${h.unavailableInstances!.join(', ')}`).join('; ');
/** Mount once for one authenticated browser identity. Remote session selection retains its full native address. */
export function FleetCabinet({creationMode=false,defaultHostId,onSelectedHostChange,onSelectSession,activityRows,client:injected}:{creationMode?:boolean;defaultHostId?:string;onSelectedHostChange?:(hostId:string)=>void;onSelectSession?:(session:FleetSession)=>void;activityRows?:readonly ActiveActivityRow[];client?:FleetClient}){
 const client=useRef(injected??createFleetClient()).current;
 // The catalog of a machine says which sessions it holds; the inventory of the
 // activity says which of them are working right now.
 const activity=useMemo(()=>activeActivityIndex(activityRows??[]),[activityRows]);
 const [hosts,setHosts]=useState<FleetHost[]>(fleetCatalog),[hostId,setHostId]=useState(defaultHostId??'');
 const [silent,setSilent]=useState('');
 const [sessionSnapshot,setSessionSnapshot]=useState<FleetSessionSnapshot<FleetSession>|null>(null);
 const allSessions=sessionSnapshot?.hostId===''?sessionSnapshot.sessions:[];
 const sessions=hostId?allSessions.filter(s=>s.address.hostId.toLowerCase()===hostId.toLowerCase()):allSessions;
 const partial=sessionSnapshot?.hostId===''&&(!sessionSnapshot.complete||sessionSnapshot.stale);
 const [loaded,setLoaded]=useState(false),[loading,setLoading]=useState(true),[error,setError]=useState(''),[hostsPollError,setHostsPollError]=useState(''),[hostsAuthRequired,setHostsAuthRequired]=useState(false),[hostsComplete,setHostsComplete]=useState<boolean|undefined>(undefined),[refresh,setRefresh]=useState(0);
 const [harness,setHarness]=useState<FleetHarness>('codex'),[name,setName]=useState(''),[cwd,setCwd]=useState(''),[model,setModel]=useState('');
 const [action,setAction]=useState<'history'|'create'>('history');
 const requestedFocus=useRef<'history'|'create'|null>(null);
 const [serviceTier,setServiceTier]=useState<'normal'|'fast'>('normal');
 const [clock,setClock]=useState(Date.now());
 const [sending,setSending]=useState(false),[receipt,setReceipt]=useState<FleetCreateReceipt|null>(null),[loadingMore,setLoadingMore]=useState(false),[showingAll,setShowingAll]=useState(false);
 const [directRead,setDirectRead]=useState(false),[view,setView]=useState<{address:MeshAddress;title:string;cwd?:string;model?:string;historyUnavailable?:boolean;messages:{text?:string;role?:string;kind?:string}[]}|null>(null),[reading,setReading]=useState(false);
 const viewRequest=useRef<AbortController|null>(null);
 const viewElement=useRef<HTMLElement|null>(null);
 const sessionsElement=useRef<HTMLElement|null>(null),nameElement=useRef<HTMLInputElement|null>(null);
 useEffect(()=>{if(view){viewElement.current?.scrollIntoView({block:'nearest'});viewElement.current?.focus({preventScroll:true});}},[view]);
 useEffect(()=>{setServiceTier('normal');},[harness,creationMode]);
 const inspect=async(address:MeshAddress)=>{
  if(!client.session)return;viewRequest.current?.abort();const abort=new AbortController();viewRequest.current=abort;setReading(true);setView(null);
  try{const r=await client.session(address,abort.signal);if(abort.signal.aborted)return;if(r.hostId!==address.hostId||r.details.session.id!==address.nativeSessionId||r.details.session.harness!==address.harness)throw new Error('foreign_session');setView({address,title:r.details.session.title??address.nativeSessionId,cwd:r.details.session.cwd,model:r.details.session.model,historyUnavailable:r.details.historyUnavailable===true,messages:(r.details.messages??[]).slice(-3)});}
  catch{if(!abort.signal.aborted)setError('Не удалось прочитать эту сессию на выбранной машине');}
  finally{if(!abort.signal.aborted)setReading(false);}
 };
 useEffect(()=>()=>viewRequest.current?.abort(),[]);
 useEffect(()=>{viewRequest.current?.abort();setView(null);setReading(false);},[hostId]);
 const [archived,setArchived]=useState<FleetIntent[]>([]);
 const ownMutation=useRef(false), initialized=useRef(false), intentStore=useRef<FleetBrowserIntent|null>(null);
 const deferUnknown=()=>{
  if(ownMutation.current||receipt?.state!=='unknown')return;
  try{intentStore.current!.archiveUnknown();setArchived(intentStore.current!.archivedUnknown());setReceipt(null);setName('');setCwd('');setModel('');setError('Предыдущий запрос сохранён для проверки. Он не отправлялся повторно.');}
  catch{setError('Не удалось сохранить запрос для проверки. Новое создание остаётся отключено.');}
 };
 useEffect(()=>{const abort=new AbortController();setLoading(true);client.hosts(abort.signal,refresh>0).then(r=>{if(abort.signal.aborted)return;setHosts(r.hosts);setHostsComplete(r.complete);setHostsAuthRequired(false);setError('');setDirectRead(r.sessionReadSupported===true);if(!initialized.current){intentStore.current=new FleetBrowserIntent(localStorage,r.scopeKey);setArchived(intentStore.current.archivedUnknown());const saved=intentStore.current.load();if(saved){setHostId(saved.request.hostId);onSelectedHostChange?.(saved.request.hostId);setName(saved.request.name);setCwd(saved.request.cwd);setHarness(saved.request.harness);setModel(saved.request.model??'');setReceipt(saved.receipt);}else if(!defaultHostId){setHostId(r.defaultHostId);onSelectedHostChange?.(r.defaultHostId);}initialized.current=true;}setLoaded(true);}).catch(cause=>{if(!abort.signal.aborted){const authRequired=cause instanceof FleetClientError&&cause.status===401;setHostsAuthRequired(authRequired);setError(authRequired?'Сервер не подтвердил право читать список машин. Войдите в кабинет владельца и повторите проверку доступа.':cause instanceof Error?cause.message:'Не удалось получить список машин.');}}).finally(()=>{if(!abort.signal.aborted)setLoading(false);});return()=>abort.abort();},[client,defaultHostId,refresh]);
 useEffect(()=>{
  if(!loaded||creationMode)return;
  let active:AbortController|undefined;
  const poll=()=>{
   if(document.visibilityState!=='visible'||active)return;
   const abort=new AbortController();active=abort;
   // Ordinary GET uses the cabinet's cached snapshot and only refreshes after
   // its TTL expires. It never asks for a forced probe or changes capabilities.
   client.hosts(abort.signal).then(r=>{
    if(abort.signal.aborted)return;
    setHosts(r.hosts);setHostsComplete(r.complete);setHostsPollError('');setHostsAuthRequired(false);setDirectRead(r.sessionReadSupported===true);
   }).catch(cause=>{
    if(!abort.signal.aborted){const authRequired=cause instanceof FleetClientError&&cause.status===401;setHostsAuthRequired(authRequired);setHostsPollError(authRequired?'Сервер не подтвердил право читать список машин. Войдите в кабинет владельца и повторите проверку доступа.':cause instanceof Error?cause.message:'Не удалось обновить состояние машин.');}
   }).finally(()=>{if(active===abort)active=undefined;});
  };
  const onVisibility=()=>{
   if(document.visibilityState==='visible')poll();
   else{active?.abort();active=undefined;}
  };
  const timer=window.setInterval(poll,30000);
  document.addEventListener('visibilitychange',onVisibility);
  return()=>{window.clearInterval(timer);document.removeEventListener('visibilitychange',onVisibility);active?.abort();};
 },[client,creationMode,loaded]);
 useEffect(()=>{if(!loaded)return;const abort=new AbortController();client.sessions(undefined,abort.signal).then(r=>{if(abort.signal.aborted)return;setSilent(silentAgents(r.hosts??[]));setSessionSnapshot({hostId:'',sessions:r.sessions,complete:r.complete&&!r.limited,limited:r.limited,stale:false,hasPrevious:true});}).catch(()=>{if(!abort.signal.aborted){setSessionSnapshot(previous=>failedSessionSnapshot(previous,''));setError('Не удалось прочитать сессии этой машины');}});return()=>abort.abort();},[client,hostId,loaded,refresh]);
 const noHostSnapshot=!loaded&&(hostsAuthRequired||Boolean(error));
 const authMissingWithoutSnapshot=hostsAuthRequired&&noHostSnapshot;
 const visibleHosts=noHostSnapshot?[]:hosts;
 const selected=visibleHosts.find(h=>h.hostId===hostId);
 const allowed=selected?.createHarnesses??[];
 useEffect(()=>{if(selected?.state!=='ready'||selected.expiresAt===null)return;const timer=window.setTimeout(()=>setClock(Date.now()),Math.max(0,selected.expiresAt-Date.now()));return()=>window.clearTimeout(timer);},[selected?.hostId,selected?.state,selected?.expiresAt]);
 const createAvailable=loaded&&!loading&&!hostsAuthRequired&&selected?.state==='ready'&&selected.expiresAt!==null&&selected.expiresAt>clock&&allowed.length>0;
 const canCreate=createAvailable&&allowed.includes(harness);
 const historyVisible=loaded&&!creationMode&&action==='history';
 const createVisible=createAvailable&&(creationMode||action==='create');
 const focusView=(next:'history'|'create')=>{
  if(next===action){
   (next==='history'?sessionsElement.current:nameElement.current)?.focus();
   return;
  }
  requestedFocus.current=next;
  setAction(next);
 };
 useEffect(()=>{
  const target=requestedFocus.current==='history'&&historyVisible?sessionsElement.current:requestedFocus.current==='create'&&createVisible?nameElement.current:null;
  if(target){requestedFocus.current=null;target.focus();}
 },[historyVisible,createVisible]);
 const pickHost=(id:string)=>{
  requestedFocus.current=null;setAction('history');setShowingAll(false);setHostId(id);onSelectedHostChange?.(id);
  if(receipt?.state!=='unknown')setReceipt(null);
 };
 useEffect(()=>{if(!allowed.includes(harness)&&allowed.length)setHarness(allowed[0]!);},[selected]);
 const loadMore=async()=>{
  if(!client.inventory||loadingMore)return;
  setLoadingMore(true);setError('');
  try{const response=await client.inventory({},undefined,hostId||undefined);const rows=response.pages.flatMap(page=>page.sessions);setSessionSnapshot({hostId:'',sessions:rows,complete:response.pages.every(page=>!page.partial),limited:false,stale:false,hasPrevious:true});setShowingAll(true);}
  catch{setError('Не удалось показать остальные чаты');}
  finally{setLoadingMore(false);}
 };
 const machineRows=visibleHosts.map(host=>{const counts=machineChatCounts(allSessions.map(session=>({hostId:session.address.hostId,working:Boolean(activity.get(`${session.address.hostId.toLowerCase()}|${session.address.harness}|${session.address.nativeSessionId}`))})),host.hostId);return {host,counts};});
 const submit=async(event:FormEvent)=>{
  event.preventDefault();if(ownMutation.current||receipt?.state==='unknown'||!canCreate)return;
  const inputId=crypto.randomUUID();const request={hostId,harness,name,cwd,...(model.trim()?{model:model.trim()}:{}),...(harness==='codex'?{serviceTier}:{}),inputId};
  try{if(!intentStore.current)throw new Error('Нет сохранённого состояния кабинета');intentStore.current.begin(request);}catch{setError('Не удалось сохранить запрос. Создание не отправлено.');return;}
  ownMutation.current=true;setSending(true);setError('');
  // One POST. Lost response locks this intent; subsequent reads are GET only.
  try{const result=await client.create(request);intentStore.current!.finish(result);setReceipt(result);if(result.state==='created')setRefresh(r=>r+1);}
  catch{setReceipt({state:'unknown',inputId,retryable:false});}
  finally{ownMutation.current=false;setSending(false);}
 };
 return <section className={`fleet-cabinet${creationMode?' fleet-cabinet-creating':''}`} aria-label="Машины и сессии">
  <header><div>{creationMode&&<><h2>Новая сессия</h2><p>Проверьте выбранную машину и заполните параметры нового чата.</p></>}</div><div className="fleet-header-actions"><button type="button" className="quiet-button" disabled={loading} onClick={()=>setRefresh(r=>r+1)}>{loading?'Обновляю…':'Обновить'}</button></div></header>
  {loading&&<div className="fleet-cabinet-loading" role="status" aria-live="polite"><div className="session-loading-orbit"><span /><span /><span /></div><strong>Получаю список машин</strong><small>Последнее известное состояние подгрузится мгновенно; свежие данные машина подтверждает в фоне.</small></div>}
  {creationMode&&selected&&<p className="fleet-creation-target"><strong>{machineName(selected)} · {machineStatus(selected)}</strong><small>{machineReason(selected)}</small></p>}
  {!creationMode&&<section className="fleet-machine-card card" aria-labelledby="fleet-machines-title"><div className="fleet-card-heading"><h3 id="fleet-machines-title">Выбор машины</h3><span>Нажмите на строку, чтобы выбрать</span></div><div className="fleet-hosts" role="listbox" aria-label="Машины"><button type="button" className={`fleet-machine-option ${!hostId?'selected':''}`} aria-selected={!hostId} onClick={()=>pickHost('')} disabled={loading||sending}><strong>Все машины</strong><span className="machine-status"><i aria-hidden="true" />Общий список</span><small>{allSessions.length} чатов</small></button>{machineRows.map(({host,counts})=><button type="button" key={host.hostId} className={`fleet-machine-option ${hostId===host.hostId?'selected':''}`} aria-selected={hostId===host.hostId} onClick={()=>pickHost(host.hostId)} disabled={loading||sending}><strong>{machineName(host)}</strong><span className={`machine-status ${host.state}`}><i aria-hidden="true" />{machineStatus(host)}</span>{counts&&<small>{counts.chats} чатов · {counts.working} работают</small>}</button>)}</div></section>}
  {creationMode&&<details className="fleet-machine-choice" open={!selected}><summary>Изменить машину</summary><fieldset className="fleet-machine-picker"><legend>Машина</legend><div className="fleet-hosts">{visibleHosts.map(h=><label key={h.hostId} className={`fleet-machine-option ${hostId===h.hostId?'selected':''}`}><input type="radio" name="fleet-machine" value={h.hostId} checked={hostId===h.hostId} disabled={loading||sending} onChange={()=>pickHost(h.hostId)}/><span><strong>{machineName(h)}</strong><span className={`machine-status ${h.state}`}>{machineStatus(h)}</span><small>{machineReason(h)}</small></span></label>)}</div></fieldset></details>}
  {!creationMode&&selected?.uiUrl&&<a className="fleet-native-link" href={selected.uiUrl}>Открыть отдельный кабинет · {machineName(selected)} ↗</a>}
  {error&&<p role="alert">{error}</p>}{hostsPollError&&<p role="alert">{hostsPollError} Показано последнее полученное состояние.</p>}{!loading&&hostsComplete===false&&<p role="status">Не все машины ответили. Кабинет проверяет связь каждые 30 секунд.</p>}{!creationMode&&sessionSnapshot?.hostId===''&&sessionSnapshot.stale&&sessionSnapshot.hasPrevious&&<p role="status">Показан последний успешно полученный список; обновить его пока не удалось.</p>}{!creationMode&&silent&&sessionSnapshot?.hostId===''&&!sessionSnapshot.stale&&<p role="status">Не отдали список чатов: {silent}. Остальные чаты показаны.</p>}{!creationMode&&partial&&!silent&&!sessionSnapshot?.stale&&!sessionSnapshot?.limited&&<p>Список сессий загружен не полностью.</p>}
  {loaded&&!creationMode&&selected&&createAvailable&&<div className="fleet-machine-actions"><button type="button" onClick={()=>focusView('create')}>Новый чат</button></div>}
  {loaded&&creationMode&&!createAvailable&&!loading&&<p role="status">{selected?'На этой машине создание пока недоступно.':'Для новой сессии выберите одну машину.'}</p>}
  {historyVisible&&<section ref={sessionsElement} tabIndex={-1} className="fleet-session-list" aria-label="Последние чаты"><div className="fleet-card-heading"><h3>Последние чаты</h3>{sessionSnapshot?.limited&&!showingAll&&<button type="button" className="quiet-button" onClick={loadMore} disabled={loadingMore}>{loadingMore?'Загружаю…':'Показать ещё'}</button>}</div>{sessionSnapshot?.hostId!==''?<p role="status">Загружаю историю…</p>:!sessions.length&&<p role="status">Чатов пока нет.</p>}<ul className="fleet-sessions">{sessions.map(s=>{const host=visibleHosts.find(h=>h.hostId===s.address.hostId);const link=host&&fleetSessionLink(host,s.address);const working=activity.get(`${s.address.hostId.toLowerCase()}|${s.address.harness}|${s.address.nativeSessionId}`);const status=working?'Выполняет задачу':['running','idle','needs_input','stopped','error'].includes(s.status)?fleetSessionStatus(s.status):'';const meta=[s.address.harness,host?.label??s.address.hostId,status,sessionWhen(s.lastActivity)].filter(Boolean).join(' · ');const body=<><strong>{s.title||s.address.nativeSessionId}</strong><span className="fleet-session-meta">{meta}</span></>;const action=directRead? <button type="button" className="fleet-session-row" onClick={()=>inspect(s.address)}>{body}</button> : onSelectSession ? <button type="button" className="fleet-session-row" onClick={()=>onSelectSession(s)}>{body}</button> : link ? <a className="fleet-session-row" href={link}>{body}</a> : <div className="fleet-session-row">{body}</div>;return <li key={s.key}>{action}</li>;})}</ul></section>}

  {historyVisible&&reading&&<p role="status">Читаю сессию выбранной машины…</p>}
  {(historyVisible||creationMode)&&view&&<article ref={viewElement} tabIndex={-1} className="fleet-session-view" aria-label="Сессия выбранной машины"><h3>{view.title}</h3><p>{hosts.find(h=>h.hostId===view.address.hostId)?.label??view.address.hostId} · {view.address.harness} · {view.model}</p><p>{view.cwd}</p>{view.historyUnavailable?<p>История этой нативной сессии пока недоступна. Сессия подтверждена; сообщения не отправлялись повторно.</p>:view.messages.length?view.messages.map((m,i)=><div key={i}><strong>{m.role==='user'?'Вы':m.role==='assistant'?'Агент':'Сообщение'}</strong><pre>{m.text??''}</pre></div>):<p>Сессия пока пустая.</p>}<button type="button" onClick={()=>setView(null)}>Закрыть просмотр</button></article>}
  {createVisible&&<form aria-label="Новая сессия" onSubmit={submit}>{!creationMode&&<><h3>Новая сессия</h3><p>{selected?`На машине: ${machineName(selected)}`:'Для создания выберите одну машину выше.'}</p></>}
   <label>Среда <select value={harness} onChange={e=>setHarness(e.target.value as FleetHarness)} disabled={!allowed.length||sending}>{allowed.map(h=><option key={h}>{h}</option>)}</select></label>
   {harness==='codex'&&<label>Режим Codex <select aria-label="Режим Codex" value={serviceTier} onChange={e=>setServiceTier(e.target.value as 'normal'|'fast')} disabled={sending}><option value="normal">Normal</option><option value="fast">Fast</option></select><small>Fast расходует больше квоты.</small></label>}
   <label>Название <input ref={nameElement} required maxLength={128} value={name} onChange={e=>setName(e.target.value)} disabled={sending}/></label>
   <label>Каталог проекта на выбранной машине <input required placeholder={hostId==='MacBook-Pro-User.local'?'/Users/user/project':'/home/roomhacker/project'} maxLength={4096} value={cwd} onChange={e=>setCwd(e.target.value)} disabled={sending}/></label>
   <label>Модель <input placeholder="По умолчанию" maxLength={128} value={model} onChange={e=>setModel(e.target.value)} disabled={sending}/></label>
   <button disabled={sending||!canCreate||receipt?.state==='unknown'}>{sending?'Создаётся…':'Создать на выбранной машине'}</button>
  </form>}
  {directRead&&receipt?.state==='created'&&receipt.address&&<button type="button" onClick={()=>inspect(receipt.address!)}>Открыть созданную сессию</button>}
  {!directRead&&receipt?.state==='created'&&receipt.address&&fleetSessionLink(hosts.find(h=>h.hostId===receipt.address!.hostId),receipt.address)&&<a className="fleet-created-link" href={fleetSessionLink(hosts.find(h=>h.hostId===receipt.address!.hostId),receipt.address)}>Открыть созданную сессию</a>}
  {receipt&&<p role="status">{receipt.state==='created'?'Сессия создана на выбранной машине.':receipt.state==='unknown'?'Ответ не получен. Создание могло завершиться; повторная отправка отключена. Проверьте список сессий.':'Сессия не создана. Проверьте доступность машины и среды.'}</p>}
  {receipt?.state==='unknown'&&<div><p>Можно сохранить этот запрос для проверки и начать другой. Исходный запрос повторно не отправляется.</p><button type="button" disabled={sending} onClick={deferUnknown}>Отложить проверку и начать другой запрос</button></div>}
  {!!archived.length&&<details><summary>Запросы с неизвестным результатом: {archived.length}</summary><ul>{archived.map(v=><li key={v.request.inputId}>{v.request.name} · {hosts.find(h=>h.hostId===v.request.hostId)?.label??v.request.hostId} · {v.request.harness}<button type="button" disabled={sending||loading} onClick={()=>{pickHost(v.request.hostId);focusView('history');}}>Показать сессии этой машины</button></li>)}</ul></details>}
 </section>;
}
