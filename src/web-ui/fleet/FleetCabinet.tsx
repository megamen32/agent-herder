import {useEffect,useMemo,useRef,useState,type FormEvent} from 'react';
import type {FleetHost,FleetSession,FleetHarness,FleetCreateReceipt} from '../../mesh/fleet-contract.js';
import {createFleetClient,FleetClientError,type FleetClient} from './client.js';
import './fleet.css';
import {FleetBrowserIntent,type FleetIntent} from './intent.js';
import type {MeshAddress,MeshSession} from '../../mesh/protocol.js';
export interface InventorySession extends MeshSession {parentAddress?:MeshAddress}
export const machineChatCounts=(rows:readonly {hostId:string;working:boolean}[]|null,hostId:string):{chats:number;working:number}|null=>rows===null?null:rows.reduce((count,row)=>row.hostId.toLowerCase()===hostId.toLowerCase()?{chats:count.chats+1,working:count.working+Number(row.working)}:count,{chats:0,working:0});
export const sessionWhen=(value:string,now=Date.now()):string=>{const timestamp=Date.parse(value);if(!Number.isFinite(timestamp))return '';const minutes=Math.max(0,Math.floor((now-timestamp)/60000));if(minutes<1)return 'Только что';if(minutes<60)return `${minutes} мин. назад`;const hours=Math.floor(minutes/60);if(hours<24)return `${hours} ч. назад`;const days=Math.floor(hours/24);return days<7?`${days} дн. назад`:new Date(timestamp).toLocaleDateString('ru-RU');};
export interface SessionInventoryPage {hostId:string;sessions:InventorySession[];nextCursor:string|null;observedAt:string|null;warming:boolean;partial:boolean;total:number;/** True when this page was served from the durable cache while one fresh read runs in the background. */stale?:boolean}
import {fleetSessionLink} from './session-link.js';
import {machineName,machineStatus,machineReason} from './machine-labels.js';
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
/** Mount once for one authenticated browser identity. Remote session selection retains its full native address. */
export function FleetCabinet({creationMode=false,defaultHostId,onSelectedHostChange,onSelectSession,activityRows,client:injected}:{creationMode?:boolean;defaultHostId?:string;onSelectedHostChange?:(hostId:string)=>void;onSelectSession?:(session:FleetSession)=>void;activityRows?:readonly ActiveActivityRow[];client?:FleetClient}){
 const client=useRef(injected??createFleetClient()).current;
 // The catalog of a machine says which sessions it holds; the inventory of the
 // activity says which of them are working right now.
 const activity=useMemo(()=>activeActivityIndex(activityRows??[]),[activityRows]);
 const [hosts,setHosts]=useState<FleetHost[]>(fleetCatalog),[hostId,setHostId]=useState(defaultHostId??'');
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
 const [sending,setSending]=useState(false),[receipt,setReceipt]=useState<FleetCreateReceipt|null>(null);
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
  useEffect(()=>{if(!loaded)return;const abort=new AbortController();client.sessions(undefined,abort.signal).then(r=>{if(abort.signal.aborted)return;setSessionSnapshot({hostId:'',sessions:r.sessions,complete:r.complete&&!r.limited,limited:r.limited,stale:false,hasPrevious:true});}).catch(()=>{if(!abort.signal.aborted){setSessionSnapshot(previous=>failedSessionSnapshot(previous,''));setError('Не удалось прочитать список чатов');}});return()=>abort.abort();},[client,loaded,refresh]);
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
  requestedFocus.current=null;setAction('history');setHostId(id);onSelectedHostChange?.(id);
  if(receipt?.state!=='unknown')setReceipt(null);
 };
 useEffect(()=>{if(!allowed.includes(harness)&&allowed.length)setHarness(allowed[0]!);},[selected]);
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
   <header><div className="fleet-header-actions"><button type="button" className="quiet-button" disabled={loading} onClick={()=>setRefresh(r=>r+1)}>{loading?'Проверяю…':authMissingWithoutSnapshot?'Повторить проверку доступа':noHostSnapshot?'Повторить чтение':'Проверить связь'}</button></div></header>
  {loading&&<div className="fleet-cabinet-loading" role="status" aria-live="polite"><div className="session-loading-orbit"><span /><span /><span /></div><strong>Получаю список машин</strong><small>Последнее известное состояние подгрузится мгновенно; свежие данные машина подтверждает в фоне.</small></div>}
  {creationMode&&selected&&<p className="fleet-creation-target"><strong>{machineName(selected)} · {machineStatus(selected)}</strong><small>{machineReason(selected)}</small></p>}
   {!creationMode&&!noHostSnapshot&&<section className="fleet-machine-card card" aria-label="Машины"><div className="fleet-machine-rows rows"><label className={`fleet-machine-row ${!hostId?'selected':''}`}><input type="radio" name="fleet-machine" value="" checked={!hostId} disabled={loading||sending} onChange={()=>pickHost('')}/><span className="fleet-machine-copy"><strong>Все машины</strong><small>Общий список</small></span>{sessionSnapshot?.complete&&<span className="fleet-machine-count">{allSessions.length} чатов</span>}</label>{visibleHosts.map(h=>{const rows=sessionSnapshot?.hostId===''&&sessionSnapshot.complete?allSessions.map(s=>({hostId:s.address.hostId,working:activity.has(`${s.address.hostId.toLowerCase()}|${s.address.harness}|${s.address.nativeSessionId}`)})):null;const counts=machineChatCounts(rows,h.hostId);return <label key={h.hostId} className={`fleet-machine-row ${hostId===h.hostId?'selected':''}`}><input type="radio" name="fleet-machine" value={h.hostId} checked={hostId===h.hostId} disabled={loading||sending} onChange={()=>pickHost(h.hostId)}/><span className="fleet-machine-copy"><strong>{machineName(h)}</strong><span className={`state ${h.state==='ready'?'ok':h.state==='offline'?'bad':'wait'}`}>{machineStatus(h)}</span></span>{counts&&<span className="fleet-machine-count">{counts.chats} чатов · {counts.working} работают</span>}</label>;})}</div></section>}
  {!creationMode&&selected?.uiUrl&&<a className="fleet-native-link" href={selected.uiUrl}>Открыть отдельный кабинет · {machineName(selected)} ↗</a>}
   {error&&<p role="alert">{error}</p>}{hostsPollError&&<p role="alert">{hostsPollError} Показано последнее полученное состояние.</p>}{!loading&&hostsComplete===false&&<p role="status">Не все машины подтвердили связь. Кабинет обновляет состояние каждые 30 секунд, пока открыт; у каждой машины указана её последняя причина.</p>}{!creationMode&&sessionSnapshot?.hostId===''&&sessionSnapshot.stale&&sessionSnapshot.hasPrevious&&<p role="status">Показан последний успешно полученный список; обновить его пока не удалось.</p>}{!creationMode&&partial&&!sessionSnapshot?.stale&&<p>Показан не весь список чатов. Состояние связи указано у каждой машины.</p>}
   {loaded&&!creationMode&&<div className="fleet-machine-actions"><button type="button" className="btn main" disabled={!createAvailable} onClick={()=>focusView('create')}>Новый чат на этой машине</button>{!createAvailable&&<small>{!selected?'Для нового чата выберите одну машину.':loading?'Проверяю доступность создания.':'На этой машине создание пока недоступно.'}</small>}</div>}
  {loaded&&creationMode&&!createAvailable&&!loading&&<p role="status">{selected?'На этой машине создание пока недоступно.':'Для новой сессии выберите одну машину.'}</p>}
   {historyVisible&&<section ref={sessionsElement} tabIndex={-1} className="fleet-session-list" aria-label="Чаты"><h3>{selected?`Чаты · ${machineName(selected)}`:'Чаты'}</h3>{sessionSnapshot?.hostId!==''?<p role="status">Загружаю чаты…</p>:!sessions.length&&<p role="status">Чатов пока нет.</p>}<ul className="fleet-sessions">{sessions.map(s=>{const working=activity.get(`${s.address.hostId.toLowerCase()}|${s.address.harness}|${s.address.nativeSessionId}`);const open=()=>directRead?inspect(s.address):onSelectSession?onSelectSession(s):undefined;const when=sessionWhen(s.lastActivity,clock);const agent=s.address.harness==='codex'?'Агент Codex':s.address.harness==='opencode'?'Агент OpenCode':s.address.harness==='zcode'?'Агент Zed':'Агент';return <li key={s.key}><button type="button" className="fleet-session-row" onClick={open}><strong>{s.title||'Чат без названия'}</strong><span>{working?'Идёт работа':agent}{when?` · ${when}`:''}</span></button></li>;})}</ul></section>}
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
