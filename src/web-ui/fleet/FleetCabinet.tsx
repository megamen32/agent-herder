import {useEffect,useMemo,useRef,useState} from 'react';
import type {FleetHost,FleetSession} from '../../mesh/fleet-contract.js';
import {createFleetClient,FleetClientError,type FleetClient} from './client.js';
import './fleet.css';
import type {MeshAddress,MeshSession} from '../../mesh/protocol.js';
export interface InventorySession extends MeshSession {parentAddress?:MeshAddress}
export interface SessionInventoryPage {hostId:string;sessions:InventorySession[];nextCursor:string|null;observedAt:string|null;warming:boolean;partial:boolean;total:number;/** True when this page was served from the durable cache while one fresh read runs in the background. */stale?:boolean}
import {machineName,machineStatus,machineReason} from './machine-labels.js';
import {fleetSessionStatus} from './session-labels.js';
import {harnessLabel} from '../session-list-quick-filters.js';
import {failedSessionSnapshot,type FleetSessionSnapshot} from './session-snapshot.js';
import {activeActivityIndex,type ActiveActivityRow} from '../active-activity.js';
// Public machine catalog only: names to show while the first answer is on its way.
const fleetCatalog:FleetHost[]=[
 {hostId:'roomhacker-server-100',label:'Сервер 100',uiUrl:'https://agent.bezrabotnyi.com',state:'stale',fetchedAt:null,expiresAt:null,generation:null,createHarnesses:[]},
 {hostId:'server-44',label:'Сервер 44',uiUrl:'https://agent44.bezrabotnyi.com',state:'stale',fetchedAt:null,expiresAt:null,generation:null,createHarnesses:[]},
 {hostId:'roomhacker-server-88',label:'Сервер 88',uiUrl:'https://agent88.bezrabotnyi.com',state:'stale',fetchedAt:null,expiresAt:null,generation:null,createHarnesses:[]},
 {hostId:'mac-mini-2012.lan',label:'Mac Mini',uiUrl:'https://agent-mac-mini.bezrabotnyi.com',state:'stale',fetchedAt:null,expiresAt:null,generation:null,createHarnesses:[]},
 {hostId:'MacBook-Pro-User.local',label:'Mac M1',uiUrl:'https://agent-mac-m1.bezrabotnyi.com',state:'stale',fetchedAt:null,expiresAt:null,generation:null,createHarnesses:[]},
];
/** Which agents did not hand over their chats, by machine; empty when all did. */
export const silentAgents=(hosts:readonly FleetHost[])=>hosts.filter(h=>h.unavailableInstances?.length).map(h=>`${machineName(h)}: ${h.unavailableInstances!.join(', ')}`).join('; ');
export type MachineChatRow = {hostId:string;working:boolean};
export const machineChatCounts = (rows:readonly MachineChatRow[]|null, hostId:string):{chats:number;working:number}|null => rows === null ? null : rows.reduce((count,row)=>row.hostId.toLowerCase()===hostId.toLowerCase()?{chats:count.chats+1,working:count.working+Number(row.working)}:count,{chats:0,working:0});
export const sessionWhen = (value:string, now=Date.now()):string => { const timestamp=Date.parse(value); if(!Number.isFinite(timestamp)) return ''; const minutes=Math.max(0,Math.floor((now-timestamp)/60000)); if(minutes<1) return 'Только что'; if(minutes<60) return `${minutes} мин. назад`; const hours=Math.floor(minutes/60); if(hours<24) return `${hours} ч. назад`; const days=Math.floor(hours/24); return days<7 ? `${days} дн. назад` : new Date(timestamp).toLocaleDateString('ru-RU'); };
export const machineTone = (host: FleetHost): 'ok'|'wait'|'bad' => host.state==='ready' ? 'ok' : host.state==='offline' ? 'bad' : 'wait';
export const machineCountsLabel = (counts:{chats:number;working:number}|null):string => !counts ? '' : !counts.chats ? 'Недавних чатов нет' : `Недавних чатов: ${counts.chats}${counts.working?`, работают ${counts.working}`:''}`;
/** An agent names a chat without a task by the time of its start; the time already stands below it. */
export const chatTitle = (title:string):string => !title.trim()||/^new session - \d{4}-\d\d-\d\dT/i.test(title)?'Без названия':title;
const hostsProblem=(cause:unknown)=>cause instanceof FleetClientError&&cause.status===401
 ?'Сервер не подтвердил право читать список машин. Войдите заново и нажмите «Обновить».'
 :cause instanceof Error?cause.message:'Не удалось получить список машин.';
const sessionState=(status:string)=>['running','needs_input','stopped','error'].includes(status)?fleetSessionStatus(status):'';
/** The machines, whether they answer, and the latest chats on them. A chat opens on the ordinary chat screen. */
export function FleetCabinet({defaultHostId,onSelectedHostChange,onOpenChat,onNewChat,activityRows,client:injected}:{defaultHostId?:string;onSelectedHostChange?:(hostId:string|undefined)=>void;onOpenChat?:(address:MeshAddress)=>void;onNewChat?:()=>void;activityRows?:readonly ActiveActivityRow[];client?:FleetClient}){
 const client=useRef(injected??createFleetClient()).current;
 // The catalog of a machine says which chats it holds; the activity says which of them work right now.
 const activity=useMemo(()=>activeActivityIndex(activityRows??[]),[activityRows]);
 const working=(a:MeshAddress)=>Boolean(activity.get(`${a.hostId.toLowerCase()}|${a.harness}|${a.nativeSessionId}`));
 const [hosts,setHosts]=useState<FleetHost[]>(fleetCatalog),[hostId,setHostId]=useState(defaultHostId??'');
 const [loaded,setLoaded]=useState(false),[loading,setLoading]=useState(true),[complete,setComplete]=useState(true);
 const [hostsError,setHostsError]=useState(''),[chatsError,setChatsError]=useState(''),[refresh,setRefresh]=useState(0);
 const [silent,setSilent]=useState(''),[chats,setChats]=useState<FleetSessionSnapshot<FleetSession>|null>(null),[loadingMore,setLoadingMore]=useState(false);
 useEffect(()=>{
  let active:AbortController|undefined,first=true;
  const read=()=>{
   if(active||(!first&&document.visibilityState!=='visible'))return;
   const abort=new AbortController(),forced=first&&refresh>0;active=abort;
   if(first)setLoading(true);
   first=false;
   // Only the button asks the machines anew; the timer reads what the server already knows.
   client.hosts(abort.signal,forced).then(r=>{
    if(abort.signal.aborted)return;
    setHosts(r.hosts);setComplete(r.complete);setHostsError('');setLoaded(true);
   }).catch(cause=>{if(!abort.signal.aborted)setHostsError(hostsProblem(cause));})
    .finally(()=>{if(active===abort)active=undefined;if(!abort.signal.aborted)setLoading(false);});
  };
  read();
  const timer=window.setInterval(read,30000);
  document.addEventListener('visibilitychange',read);
  return()=>{window.clearInterval(timer);document.removeEventListener('visibilitychange',read);active?.abort();};
 },[client,refresh]);
 useEffect(()=>{
  if(!loaded)return;
  const abort=new AbortController();
  client.sessions(undefined,abort.signal).then(r=>{
   if(abort.signal.aborted)return;
   setSilent(silentAgents(r.hosts??[]));setChatsError('');
   setChats({hostId:'',sessions:r.sessions,complete:r.complete&&!r.limited,limited:r.limited,stale:false,hasPrevious:true});
  }).catch(()=>{if(!abort.signal.aborted){setChats(previous=>failedSessionSnapshot(previous,''));setChatsError('Не удалось прочитать чаты.');}});
  return()=>abort.abort();
 },[client,loaded,refresh]);
 const loadMore=async()=>{
  if(!client.inventory||loadingMore)return;
  setLoadingMore(true);
  try{const r=await client.inventory({},undefined,hostId||undefined);setChatsError('');setChats({hostId:'',sessions:r.pages.flatMap(page=>page.sessions).map(row=>({...row,key:JSON.stringify(row.address)})),complete:r.pages.every(page=>!page.partial),limited:false,stale:false,hasPrevious:true});}
  catch{setChatsError('Не удалось показать остальные чаты.');}
  finally{setLoadingMore(false);}
 };
 const pick=(id:string)=>{setHostId(id);onSelectedHostChange?.(id||undefined);};
 const shown=loaded||!hostsError?hosts:[];
 const selected=shown.find(h=>h.hostId===hostId);
 const all=chats?.sessions??[];
 const rows=hostId?all.filter(s=>s.address.hostId.toLowerCase()===hostId.toLowerCase()):all;
 const counted=chats?all.map(s=>({hostId:s.address.hostId,working:working(s.address)})):null;
 const nameOf=(id:string)=>{const host=shown.find(h=>h.hostId===id);return host?machineName(host):id;};
 return <section className="fleet-cabinet" aria-label="Машины и чаты">
  <header><button type="button" className="btn" disabled={loading} onClick={()=>setRefresh(r=>r+1)}>{loading?'Обновляю…':'Обновить'}</button></header>
  {hostsError&&<p className="notice bad" role="alert">{hostsError}{loaded&&' Ниже последнее известное состояние.'}</p>}
  {loaded&&!complete&&<p className="notice wait" role="status">Не все машины ответили. Проверяю связь каждые 30 секунд.</p>}
  <ul className="rows fleet-machines" aria-label="Машины">{shown.map(host=>{
   const counts=machineChatCounts(counted,host.hostId);
   return <li key={host.hostId}><button type="button" className="fleet-machine" aria-pressed={hostId===host.hostId} disabled={!loaded} onClick={()=>pick(hostId===host.hostId?'':host.hostId)}>
    <span className="row-top"><strong>{machineName(host)}</strong><span className={`state ${loaded?machineTone(host):''}`}>{loaded?machineStatus(host):'Проверяю…'}</span></span>
    <span className="row-sub">{loaded&&host.state!=='ready'?machineReason(host):machineCountsLabel(counts)}</span>
   </button></li>;})}</ul>
  <MachineHelpers />
  {loaded&&<section className="fleet-chats" aria-label="Последние чаты">
   <div className="fleet-chats-head"><h2 className="section-title">{selected?`Чаты: ${machineName(selected)}`:'Последние чаты'}</h2>
    {selected&&<div className="page-actions"><button type="button" className="btn" onClick={()=>pick('')}>Все машины</button>{selected.createHarnesses.length>0&&<button type="button" className="btn main" onClick={onNewChat}>Новый чат здесь</button>}</div>}</div>
   {chatsError&&<p className="notice bad" role="alert">{chatsError}{chats?.hasPrevious&&' Ниже последний полученный список.'}</p>}
   {silent&&<p className="notice wait" role="status">Не ответили агенты: {silent}. Остальные чаты показаны.</p>}
   {!chats?<p className="hint" role="status">Загружаю чаты…</p>:!rows.length?!chatsError&&<p className="hint" role="status">Здесь пока нет чатов.</p>
    :<ul className="rows">{rows.map(s=><li key={s.key}><button type="button" className="fleet-chat" onClick={()=>onOpenChat?.(s.address)}>
      <strong>{chatTitle(s.title)}</strong>
      <span className="row-sub">{[working(s.address)?'Работает':sessionState(s.status),harnessLabel(s.address.harness),selected?'':nameOf(s.address.hostId),sessionWhen(s.lastActivity)].filter(Boolean).join(' · ')}</span>
     </button></li>)}</ul>}
   {chats?.limited&&<button type="button" className="btn fleet-more" onClick={loadMore} disabled={loadingMore}>{loadingMore?'Загружаю…':'Показать все чаты'}</button>}
  </section>}
 </section>;
}

type Helper = {
  id: string;
  label: string;
  configured: boolean;
  enabled: boolean | null;
  active: boolean | null;
  lastRun: string | null;
  lastResult: string | null;
  fault: string | null;
};

const helpersUrl = '/api/fleet/helpers';

async function loadHelpers(signal?: AbortSignal): Promise<Helper[]> {
  const response = await fetch(helpersUrl, {cache: 'no-store', signal});
  if (!response.ok) throw new Error('Не удалось прочитать список помощников.');
  return await response.json();
}

function faultLabel(code: string): string {
  switch (code) {
    case 'unit_unavailable': return 'Нет данных от systemd';
    case 'condition_failed': return 'Не выполнено условие запуска';
    case 'not_running': return 'Включён, но не работает';
    case 'exit-code': return 'Завершился с ошибкой';
    case 'timeout': return 'Превышено время работы';
    default: return `Ошибка systemd: ${code}`;
  }
}

function MachineHelpers() {
  const [rows, setRows] = useState<Helper[] | null>(null);
  const [pending, setPending] = useState<string | null>(null);
  const [error, setError] = useState('');

  useEffect(() => {
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15_000)]);
    loadHelpers(signal).then(result => {
      if (!controller.signal.aborted) setRows(result);
    }, () => {
      if (!controller.signal.aborted) setError('Не удалось прочитать состояние помощников.');
    });
    return () => controller.abort();
  }, []);

  async function refresh() {
    setPending('');
    setError('');
    try {
      setRows(await loadHelpers(AbortSignal.timeout(15_000)));
    } catch {
      setRows(null);
      setError('Не удалось обновить состояние помощников.');
    } finally {
      setPending(null);
    }
  }

  async function change(row: Helper) {
    if (pending !== null || row.enabled === null) return;
    const enabled = !row.enabled;
    setPending(row.id);
    setError('');
    try {
      const response = await fetch(`${helpersUrl}/${encodeURIComponent(row.id)}`, {
        method: 'PUT',
        headers: {'Content-Type': 'application/json'},
        body: JSON.stringify({enabled}),
        signal: AbortSignal.timeout(65_000),
      });
      if (response.ok || (response.status === 409 && response.headers.get('content-type')?.includes('application/json'))) {
        const actual: Helper = await response.json();
        setRows(previous => previous?.map(item => item.id === actual.id ? actual : item) ?? null);
        if (!response.ok) setError('Не удалось применить переключение. Показано состояние по ответу systemd.');
      } else {
        throw new Error();
      }
    } catch {
      // A failed reply does not establish that the action had no effect. Read
      // again instead of automatically resending the mutation.
      try {
        setRows(await loadHelpers(AbortSignal.timeout(15_000)));
        setError('Не получено подтверждение переключения. Состояние перечитано.');
      } catch {
        setRows(null);
        setError('Не удалось проверить переключение. Обновите список перед новой попыткой.');
      }
    } finally {
      setPending(null);
    }
  }

  return <section className="fleet-chats" aria-label="Помощники на этой машине">
    <div className="fleet-chats-head">
      <h2 className="section-title">Помощники на машине этого сайта</h2>
      <button type="button" className="btn" onClick={refresh} disabled={pending !== null || (rows === null && !error)}>Обновить</button>
    </div>
    {error && <p className="notice bad" role="alert">{error}</p>}
    {!rows ? !error && <p className="hint" role="status">Читаю состояние помощников…</p> :
      rows.length === 0 ? <p className="hint">Нет помощников, установленных Пастухом.</p> :
      <ul className="rows">
        {rows.map(row => <li key={row.id} className="fleet-machine">
          <div className="row-top">
            <strong>{row.label}</strong>
            {row.enabled === null ? <span>Состояние неизвестно</span> :
              <button type="button" className="btn" role="switch" aria-checked={row.enabled}
                aria-label={row.label}
                disabled={pending !== null || (!row.configured && !row.enabled)}
                onClick={() => change(row)}>
                {pending === row.id ? 'Проверяю…' : row.enabled ? 'Включён' : 'Выключен'}
              </button>}
          </div>
          <div className="row-sub">
            Последний запуск: {row.lastRun ?? 'нет данных'}
            {row.active && ' · Работает сейчас'}
            {row.lastResult === 'success' && ' · Успешно'}
            {!row.configured && ' · Требуется настройка'}
          </div>
          {row.fault && <div className="row-sub">{faultLabel(row.fault)}</div>}
        </li>)}
      </ul>}
  </section>;
}
