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
type VersionedHost = FleetHost & {
 herder?: {version?:string|null;protocolVersion?:string|null;compatibility?:string};
};

export function fleetVersionLabel(info: VersionedHost["herder"]): string {
 if (!info) return "";
 const status = ({
  compatible:"Совместимо",legacy:"Прежний протокол, версия не сообщена",unknown:"Совместимость не подтверждена",
  update_peer:"Несовместимо: обновите этот узел",update_local:"Несовместимо: обновите Herder на этой машине",
 } as Record<string,string>)[info.compatibility ?? ""] ?? "Совместимость не подтверждена";
 return [info.version, info.protocolVersion && `протокол ${info.protocolVersion}`, status].filter(Boolean).join(" · ");
}

const fleetCatalog:VersionedHost[]=[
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
 const [hosts,setHosts]=useState<VersionedHost[]>(fleetCatalog),[hostId,setHostId]=useState(defaultHostId??'');
 const [localVersion,setLocalVersion]=useState<string>();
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
    const version = (r as {localVersion?: unknown}).localVersion;
    setLocalVersion(typeof version === "string" ? version : undefined);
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
  <header><button type="button" className="btn" disabled={loading} onClick={()=>setRefresh(r=>r+1)}>{loading?'Обновляю…':'Обновить'}</button>
   {localVersion&&<p className="hint">Herder на этой машине: {localVersion}</p>}
  </header>
  {hostsError&&<p className="notice bad" role="alert">{hostsError}{loaded&&' Ниже последнее известное состояние.'}</p>}
  {loaded&&!complete&&<p className="notice wait" role="status">Не все машины ответили. Проверяю связь каждые 30 секунд.</p>}
  <ul className="rows fleet-machines" aria-label="Машины">{shown.map(host=>{
   const counts=machineChatCounts(counted,host.hostId);
   return <li key={host.hostId}><button type="button" className="fleet-machine" aria-pressed={hostId===host.hostId} disabled={!loaded} onClick={()=>pick(hostId===host.hostId?'':host.hostId)}>
    <span className="row-top"><strong>{machineName(host)}</strong><span className={`state ${loaded?machineTone(host):''}`}>{loaded?machineStatus(host):'Проверяю…'}</span></span>
    <span className="row-sub">{loaded&&host.state!=='ready'?machineReason(host):machineCountsLabel(counts)}</span>
    {loaded&&<span className="row-sub">{fleetVersionLabel(host.herder??{})}</span>}
   </button></li>;})}</ul>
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

export interface ViewCacheSettings {hours:number;maxMiB:number}
export const defaultViewCacheSettings:ViewCacheSettings={hours:24,maxMiB:32};
const settingsKey='agent-herder.session-view-cache-settings.v1';
export function readViewCacheSettings(storage:Pick<Storage,'getItem'>):ViewCacheSettings {
 try{const r=JSON.parse(storage.getItem(settingsKey)??'null');if(r&&[0,24,72,168].includes(r.hours)&&[16,32,64].includes(r.maxMiB))return {hours:r.hours,maxMiB:r.maxMiB};}catch{}
 return {...defaultViewCacheSettings};
}
export function writeViewCacheSettings(storage:Pick<Storage,'setItem'>,s:ViewCacheSettings){storage.setItem(settingsKey,JSON.stringify(s));}
export interface CacheRow {key:string;scope:string;savedAt:number;accessedAt:number;bytes:number;json:string}
export type CacheIndex=Omit<CacheRow,'json'>;
export interface ViewCacheStore {touch?(key:string,now:number):Promise<void>;retain?(scope:string):Promise<void>;read(key:string):Promise<CacheRow|undefined>;commit(row:CacheRow|undefined,settings:ViewCacheSettings,now:number):Promise<void>;clear():Promise<void>}
export function cacheRemovals(rows:CacheIndex[],settings:ViewCacheSettings,now:number):string[]{let bytes=0,count=0;return [...rows].sort((a,b)=>b.accessedAt-a.accessedAt).filter(r=>{if(!liveCacheRow(r,settings,now))return true;bytes+=r.bytes;return ++count>128||bytes>settings.maxMiB*1024*1024;}).map(r=>r.key);}
function liveCacheRow(row:CacheIndex,s:ViewCacheSettings,time:number){return s.hours>0&&Number.isFinite(row.savedAt)&&row.savedAt<=time&&time-row.savedAt<s.hours*3600000&&Number.isSafeInteger(row.bytes)&&row.bytes>0&&row.bytes<=1024*1024;}
export function indexedViewCacheStore():ViewCacheStore {
 let connection:Promise<IDBDatabase>|undefined;
 const db=()=>connection??=new Promise((resolve,reject)=>{const r=indexedDB.open('agent-herder-session-views',1);r.onupgradeneeded=()=>r.result.createObjectStore('views',{keyPath:'key'});r.onsuccess=()=>resolve(r.result);r.onerror=()=>reject(r.error);r.onblocked=()=>reject(new Error('cache_blocked'));});
 return {
  read:async key=>{const connection=await db();return new Promise((resolve,reject)=>{const r=connection.transaction('views','readonly').objectStore('views').get(key);r.onsuccess=()=>resolve(r.result);r.onerror=()=>reject(r.error);});},
  commit:async(row,settings,now)=>{const connection=await db();return new Promise<void>((resolve,reject)=>{const t=connection.transaction('views','readwrite'),store=t.objectStore('views'),rows:CacheIndex[]=[];const cursor=store.openCursor();cursor.onsuccess=()=>{const c=cursor.result;if(c){const {key,scope,savedAt,accessedAt,bytes}=c.value;if(key!==row?.key)rows.push({key,scope,savedAt,accessedAt,bytes});c.continue();return;}if(row)rows.unshift(row);const remove=cacheRemovals(rows,settings,now);for(const key of remove)store.delete(key);if(row&&!remove.includes(row.key))store.put(row);};cursor.onerror=()=>{t.abort();};t.oncomplete=()=>resolve();t.onerror=()=>reject(t.error);t.onabort=()=>reject(t.error);});},
  touch:async(key,now)=>{const connection=await db();return new Promise<void>((resolve,reject)=>{
    const tx=connection.transaction('views','readwrite'), store=tx.objectStore('views'), read=store.get(key);
    read.onsuccess=()=>{const row:CacheRow|undefined=read.result;if(row&&row.accessedAt<now)store.put({...row,accessedAt:now});};
    tx.oncomplete=()=>resolve();tx.onabort=()=>reject(tx.error);
  });},
  retain:async scope=>{const connection=await db();return new Promise<void>((resolve,reject)=>{
    const tx=connection.transaction('views','readwrite'),read=tx.objectStore('views').openCursor();
    read.onsuccess=()=>{const cursor=read.result;if(cursor){if(cursor.value.scope!==scope)cursor.delete();cursor.continue();}};
    tx.oncomplete=()=>resolve();tx.onabort=()=>reject(tx.error);
  });},
  clear:async()=>{const connection=await db();return new Promise<void>((resolve,reject)=>{const t=connection.transaction('views','readwrite');t.objectStore('views').clear();t.oncomplete=()=>resolve();t.onerror=()=>reject(t.error);});}
 };
}
export type StoredCopy<T> = {value:T;savedAt:number};
type CacheAddress=MeshAddress | readonly ['chat-list' | 'work-board', string];

export class SessionViewCache {
 private writes:Promise<unknown>=Promise.resolve();
 private allowedScope:string|undefined;
 authorize(scope:string){this.allowedScope=scope;}
 constructor(private readonly store:ViewCacheStore,private readonly settings:()=>ViewCacheSettings,private readonly now=Date.now){}
 private key(scope:string,address:CacheAddress){
  return JSON.stringify([scope,...('hostId' in address?[address.hostId,address.harness,address.nativeSessionId]:address)]);
 }
 private run<T>(fn:()=>Promise<T>):Promise<T|undefined>{const p=this.writes.then(fn).catch(()=>undefined);this.writes=p;return p;}
 async get<T>(scope:string,address:CacheAddress):Promise<StoredCopy<T>|undefined>{
  if(!scope||(this.allowedScope!==scope)||!this.settings().hours)return;
  try {
   const row=await this.store.read(this.key(scope,address));
   if(!row||row.scope!==scope)return;
   if(!liveCacheRow(row,this.settings(),this.now())){await this.prune();return;}
   if(row.bytes!==new TextEncoder().encode(row.json).length)return;
   const value=JSON.parse(row.json) as T;
   if(this.allowedScope!==scope)return;
   const now=this.now();
   if(this.store.touch)void this.store.touch(row.key,now).catch(()=>undefined);
   else await this.run(()=>this.store.commit({...row,accessedAt:now},this.settings(),now));
   return {value,savedAt:row.savedAt};
  } catch { return undefined; }
 }
 put(scope:string,address:CacheAddress,value:unknown):Promise<unknown>{return this.run(async()=>{
  if(!scope||(this.allowedScope!==scope)||!this.settings().hours)return;
  const json=JSON.stringify(value),bytes=new TextEncoder().encode(json).length;
  if(bytes>1024*1024)return;
  const key=this.key(scope,address),time=this.now();
  await this.store.commit({key,scope,json,bytes,savedAt:time,accessedAt:time},this.settings(),time);
 });}
 retain(scope:string){return this.run(async()=>{await this.store.retain?.(scope);return true;});}
 prune(){return this.run(async()=>this.store.commit(undefined,this.settings(),this.now()));}
 clear(){return this.run(()=>this.store.clear());}
}

export function storedCopyLabel(savedAt:number):string{
 return 'Сохранённая копия · '+new Date(savedAt).toLocaleString('ru-RU',{dateStyle:'short',timeStyle:'short'});
}

export type CacheIdentity = {scope:string;localHostId:string};
const identityNotice = 'agent-herder.cache-account';

export function parseCacheIdentity(value:unknown):CacheIdentity|undefined{
 if(!value||typeof value!=='object'||!('scope' in value)||!('localHostId' in value))return;
 const {scope,localHostId}=value;
 if(typeof scope==='string'&&/^[a-f0-9]{64}$/.test(scope)&&typeof localHostId==='string'&&localHostId.length)
  return {scope,localHostId};
}

export function useCacheIdentity(cache:SessionViewCache){
 const [identity,setIdentity]=useState<CacheIdentity>(),[generation,revise]=useState(0);
 useEffect(()=>{
  // No cached view is readable until the current owner SSO scope is verified.
  cache.authorize('');
  let current:CacheIdentity|undefined,request:AbortController|undefined,retainedScope="";
  const notify=(scope:string)=>{
   try { localStorage.setItem(identityNotice,scope); } catch { /* no cross-tab signal */ }
  };
  const drop=()=>{
   cache.authorize('');current=undefined;retainedScope='';setIdentity(undefined);revise(n=>n+1);
  };
  const read=async()=>{
   request?.abort();const run=request=new AbortController();
   try{
    const response=await fetch('/api/fleet/cache-identity',{cache:'no-store',redirect:'manual',signal:AbortSignal.any([run.signal,AbortSignal.timeout(5000)])});
    if(run.signal.aborted)return;
    if(response.type==='opaqueredirect'||response.status===401||response.status===403){
     if(current)drop();void cache.clear();notify('');return;
    }
    const next=response.ok?parseCacheIdentity(await response.json()):undefined;
    if(!next||run.signal.aborted)return;
    if(current?.scope!==next.scope||current.localHostId!==next.localHostId){
     if(current)drop();
     cache.authorize(next.scope);current=next;setIdentity(next);notify(next.scope);
    }
    if(retainedScope!==next.scope&&await cache.retain(next.scope)&&!run.signal.aborted)retainedScope=next.scope;
   }catch{ /* Network or IndexedDB failure does not stop live reads. */ }
  };
  const visible=()=>{if(!document.hidden)void read();};
  const changed=(event:StorageEvent)=>{
   if(event.key!==identityNotice||event.newValue===current?.scope)return;
   if(current)drop();visible();
  };
  void read();
  const timer=setInterval(visible,15000);
  document.addEventListener('visibilitychange',visible);
  window.addEventListener('pageshow',visible);
  window.addEventListener('storage',changed);
  return ()=>{request?.abort();clearInterval(timer);document.removeEventListener('visibilitychange',visible);
   window.removeEventListener('pageshow',visible);window.removeEventListener('storage',changed);};
 },[cache]);
 return {identity,generation};
}

export function useStoredList<T>(cache:SessionViewCache,scope:string,key:string,enabled:boolean,generation:number){
 const [copy,setCopy]=useState<(StoredCopy<T>&{scope:string;key:string;generation:number})>();
 useEffect(()=>{
  if(!enabled||!scope)return;
  let active=true;
  void cache.get<T>(scope,['chat-list',key]).then(row=>{if(active)setCopy(row&&{...row,scope,key,generation});});
  return ()=>{active=false;};
 },[cache,scope,key,enabled,generation]);
 return enabled&&copy?.scope===scope&&copy.key===key&&copy.generation===generation?copy:undefined;
}
