import { taskOptions } from "../effort-tier-policy.js";
import {createHash} from 'node:crypto';
import {addressKey,isBrowserMeshHarness,unwrapResult,type MeshAddress} from './protocol.js';
import {projectPeerSession,type GptAdminTransport} from './gptadmin.js';
import {fleetHarnesses,supportsFleetChatDetails,type FleetHostDefinition,type FleetHost,type FleetScope,type FleetView,type FleetSession,type FleetCreateRequest,type FleetCreateReceipt,type FleetSessionTarget,type FleetSessionTargetReceipt} from './fleet-contract.js';
import {normalizeHostId} from '../coordination-notes.js';
import {FleetCreateJournal} from './fleet-create-journal.js';
import type {SessionInventoryPage,InventorySession} from './session-page.js';
import type {RustCoreHostSelector} from './rust-core-client.js';
import {fleetSessionControlSchema,type FleetSessionControl,type FleetSessionResponse} from './fleet-session-control.js';
import {searchSessionFleet} from '../session-search-fleet.js';
import type {SessionSearchQuery} from '../session-search.js';
import type {FleetDiskCacheStore,FleetDiskSnapshotRecord} from './fleet-disk-cache.js';
type Context=FleetScope&{hostId:string;credentialGeneration?:string};
type Cached={revision:number;host:FleetHost;sessions:FleetSession[];complete:boolean;limited:boolean;target:string;inventorySupported?:boolean};
export interface FleetDependencies {hosts:readonly FleetHostDefinition[];scope:FleetScope;transportFactory:(context:Context)=>GptAdminTransport;rustCore?:RustCoreHostSelector;now?:()=>number;ttlMs?:number;readDeadlineMs?:number;discoveryDeadlineMs?:number;createDeadlineMs?:number;journalPath?:string;credentialGeneration?:string;
/** Durable display cache of the last known hosts/sessions/pages/views. Optional: absent keeps the pure in-memory behavior every existing test pins down. */
diskCache?:FleetDiskCacheStore;
/** After the first successful discovery the service keeps its snapshot and the first inventory pages warm in the background at this interval; 0 or undefined disables the loop. */
warmIntervalMs?:number;
/** Stale-while-revalidate window: an expired-but-recent snapshot or page is served instantly while one fresh read runs in the background; 0 or undefined disables serving stale data. */
staleServeMs?:number}
/** Service scope is supplied by authenticated server code, never by request bodies. */
export class FleetCabinetService {
 private readonly transports=new Map<string,GptAdminTransport>();
 private readonly cache=new Map<string,Cached>();
 private readonly inventoryCache=new Map<string,{expiresAt:number;bytes:number;page:SessionInventoryPage}>();
 private readonly inventoryPending=new Map<string,Promise<SessionInventoryPage>>();
 /** Last served first page per host for the stale-while-revalidate window. */
 private readonly pageByHost=new Map<string,{page:SessionInventoryPage;revision:number;savedAt:number}>();
 private readonly sessionReadsInFlight=new Set<string>();
 private warmTimer?:ReturnType<typeof setInterval>;
 private warming=false;
 private diskHydrated=false;
 private diskHydrating?:Promise<void>;
 private get staleServeMs(){return this.deps.staleServeMs??0;}
 private inventoryResult(page:SessionInventoryPage):SessionInventoryPage{
  const result=structuredClone(page);
  if(result.warming||result.observedAt===null||this.now()-Date.parse(result.observedAt)>60000)result.partial=true;
  return result;
 }
 /** A served-from-cache page is honest about it: display data, one fresh read already running. */
 private stalePageResult(page:SessionInventoryPage):SessionInventoryPage{
  const result=this.inventoryResult(page);
  return {...result,partial:true,stale:true};
 }
 private async inventoryPage(host:Cached,cursor:string|undefined,limit:number,read:()=>Promise<SessionInventoryPage>):Promise<SessionInventoryPage>{
  const now=this.now();for(const[k,v]of this.inventoryCache)if(v.expiresAt<=now)this.inventoryCache.delete(k);
  const key=JSON.stringify([host.host.hostId,host.revision,cursor??'',limit]);
  const cached=this.inventoryCache.get(key);if(cached)return this.inventoryResult(cached.page);
  const pending=this.inventoryPending.get(key);if(pending)return this.inventoryResult(await pending);
  // Stale-while-revalidate: the last first page of this host answers instantly
  // while one fresh read runs in the background, so an open browser never
  // waits for the slow fleet discovery it has already seen.
  if(cursor===undefined&&this.staleServeMs>0){
   const remembered=this.pageByHost.get(host.host.hostId);
   if(remembered&&this.now()-remembered.savedAt<this.staleServeMs){this.backgroundPageRead(host,cursor,limit,read,key);return this.stalePageResult(remembered.page);}
   const disk=this.diskCache?await this.diskCache.readInventoryPage(this.browserScopeKey,host.host.hostId).catch(()=>undefined):undefined;
   if(disk&&disk.version===1&&Number.isFinite(disk.savedAt)&&this.now()-disk.savedAt<this.staleServeMs&&disk.page&&disk.page.hostId===host.host.hostId&&Array.isArray(disk.page.sessions)){
    this.pageByHost.set(host.host.hostId,{page:disk.page,revision:host.revision,savedAt:disk.savedAt});
    this.backgroundPageRead(host,cursor,limit,read,key);
    return this.stalePageResult(disk.page);
   }
  }
  if(this.inventoryPending.size>=6)throw new Error('inventory_reads_busy');
  return this.inventoryResult(await this.startPageRead(host,cursor,limit,read,key));
 }
 private startPageRead(host:Cached,cursor:string|undefined,limit:number,read:()=>Promise<SessionInventoryPage>,key:string):Promise<SessionInventoryPage>{
  const operation=read().then(page=>{
   if(this.cache.get(host.host.hostId)?.revision!==host.revision)throw new Error('inventory_owner_observation_changed');
   this.rememberPage(host,cursor,limit,page);
   return page;
  }).finally(()=>{this.inventoryPending.delete(key);});this.inventoryPending.set(key,operation);return operation;
 }
 private backgroundPageRead(host:Cached,cursor:string|undefined,limit:number,read:()=>Promise<SessionInventoryPage>,key:string):void{
  if(this.inventoryPending.has(key)||this.inventoryPending.size>=6)return;
  this.startPageRead(host,cursor,limit,read,key).catch(()=>undefined);
 }
 private rememberPage(host:Cached,cursor:string|undefined,limit:number,page:SessionInventoryPage):void{
  const bytes=Buffer.byteLength(JSON.stringify(page));if(bytes>524288)return;
  const key=JSON.stringify([host.host.hostId,host.revision,cursor??'',limit]);
  this.inventoryCache.set(key,{page:structuredClone(page),bytes,expiresAt:this.now()+30000});
  let total=[...this.inventoryCache.values()].reduce((n,p)=>n+p.bytes,0);for(const[k,p]of this.inventoryCache){if(total<=2097152&&this.inventoryCache.size<=32)break;total-=p.bytes;this.inventoryCache.delete(k);}
  if(cursor===undefined){
   this.pageByHost.set(host.host.hostId,{page:structuredClone(page),revision:host.revision,savedAt:this.now()});
   if(this.diskCache)void this.diskCache.writeInventoryPage(this.browserScopeKey,{version:1,savedAt:this.now(),hostId:host.host.hostId,page}).catch(()=>undefined);
  }
 }
 private pending?:Promise<FleetView>;
 private sessionReads=0;
 private lastReadAt:number|null=null;
 private readRevision=0;
 private readonly journal?:FleetCreateJournal;
 private readonly diskCache?:FleetDiskCacheStore;
 constructor(private readonly deps:FleetDependencies){
  this.deps={...deps,scope:Object.freeze({...deps.scope}),hosts:deps.hosts.map(h=>Object.freeze({...h}))};
  if(!deps.hosts.length||deps.hosts.length>5||new Set(deps.hosts.map(h=>h.hostId)).size!==deps.hosts.length)throw new Error('Expected 1..5 unique fleet hosts');
  if(deps.journalPath)this.journal=new FleetCreateJournal(this.deps.journalPath!,this.deps.scope);
  this.diskCache=deps.diskCache;
 }
 get canReadSession(){return typeof this.transport(this.deps.hosts[0]!.hostId).readSession==='function';}
 async search(input:SessionSearchQuery&{hostId?:string}){
  return searchSessionFleet(input,this.deps.hosts.map(host=>({hostId:host.hostId,target:`mcp:shell:${host.hostId}:AgentHerder`})),(peer,args)=>this.transport(peer.hostId).call(peer.target,'session_search_local',args as unknown as Record<string,unknown>),this.deps.readDeadlineMs??10000);
 }
 async requestSession(address:{hostId:string;harness:string;nativeSessionId:string},control:FleetSessionControl):Promise<FleetSessionResponse>{
  const {hostId,harness,nativeSessionId}=address;
  const request=fleetSessionControlSchema.parse(control);
  const supported=request.operation==='details'?supportsFleetChatDetails(harness):fleetHarnesses.some(value=>value===harness);
  if(!this.deps.hosts.some(h=>h.hostId===hostId)||!supported||!validText(nativeSessionId,512))throw new Error('fleet_session_invalid');
  await this.selectedHost(hostId);
  const transport=this.transport(hostId),target=`mcp:shell:${hostId}:AgentHerder`;
  // A transport may offer only owner history. Browser chats always use that read-only route.
  if(request.operation==='details'&&(!transport.requestSession||isBrowserMeshHarness(harness))){
   if(!transport.readSessionDetails)throw new Error('fleet_session_read_unavailable');
   const view=record(await this.readFromPeer(transport.readSessionDetails.bind(transport),{hostId,harness,nativeSessionId}));
   const details=record(view?.details),session=record(details?.session);
   if(view?.hostId!==hostId||session?.id!==nativeSessionId||session.harness!==harness
    ||(session.hostId!==undefined&&session.hostId!==hostId))throw new Error('fleet_session_response_identity_mismatch');
   const metadataOnly=details?.historyUnavailable===true&&details.messages===undefined;
   if(!metadataOnly&&!Array.isArray(details?.messages))throw new Error('fleet_session_history_invalid');
   return {hostId,status:200,body:{...details,readOnly:true}};
  }
  if(!transport.requestSession)throw new Error('fleet_session_control_unavailable');
  const response=await transport.requestSession(target,harness,nativeSessionId,request);
  if(response.hostId!==hostId)throw new Error('fleet_session_response_identity_mismatch');
  return response;
 }
 async readSession(input:{hostId:string;harness:string;nativeSessionId:string}):Promise<unknown>{
  const address=Object.freeze({...input});
  if(!this.deps.hosts.some(h=>h.hostId===address.hostId)||!(address.harness==='minimax-code'||supportsFleetChatDetails(address.harness))||!validText(address.nativeSessionId,512))throw new Error('fleet_session_invalid');
  await this.selectedHost(address.hostId);
  const transport=this.transport(address.hostId);if(!transport.readSession)throw new Error('fleet_session_read_unavailable');
  const read=transport.readSession.bind(transport);
  if(this.diskCache){
   // The last saved read-only view answers instantly while one fresh read
   // runs in the background; the cabinet renders display data only and the
   // next poll replaces it with the live view.
   const cached=await this.diskCache.readSessionView(this.browserScopeKey,address).catch(()=>undefined);
   if(cached&&cached.version===1&&Number.isFinite(cached.savedAt)){
    void this.backgroundSessionRead(read,address);
    return cached.view&&typeof cached.view==='object'?{...(cached.view as Record<string,unknown>),servedFromCacheAt:cached.savedAt}:cached.view;
   }
  }
  return await this.foregroundSessionRead(read,address);
 }
 private async readFromPeer(read:NonNullable<GptAdminTransport['readSession']>,address:MeshAddress):Promise<unknown>{
  if(this.sessionReads>=3)throw new Error('fleet_session_read_unavailable');
  this.sessionReads++;
  try{
   return await read(`mcp:shell:${address.hostId}:AgentHerder`,address.harness,address.nativeSessionId);
  }finally{this.sessionReads--;}
 }
 private async foregroundSessionRead(read:NonNullable<GptAdminTransport['readSession']>,address:MeshAddress):Promise<unknown>{
  const view=await this.readFromPeer(read,address);
  if(this.diskCache)void this.diskCache.writeSessionView(this.browserScopeKey,address,{version:1,savedAt:this.now(),view}).catch(()=>undefined);
  return view;
 }
 private async backgroundSessionRead(read:(target:string,harness:string,sessionId:string)=>Promise<unknown>,address:{hostId:string;harness:string;nativeSessionId:string}):Promise<void>{
  const key=`${address.hostId}:${address.harness}:${address.nativeSessionId}`;
  if(this.sessionReads>=3||this.sessionReadsInFlight.has(key))return;
  this.sessionReadsInFlight.add(key);
  try{await this.foregroundSessionRead(read,address);}catch{/* the saved view stays served; the next request retries */}finally{this.sessionReadsInFlight.delete(key);}
 }
 /** Canonical spelling of a configured machine, so one machine has one name. */
 private canonicalHost(hostId:string):string|undefined{
  const wanted=typeof hostId==='string'?hostId.trim().toLowerCase():'';
  return this.deps.hosts.find(h=>h.hostId.toLowerCase()===wanted)?.hostId;
 }
 /**
  * Address one already existing fleet session and override its work machine and/or
  * work directory. The mutation travels through the existing session control channel,
  * so fleet sessions keep one remote path instead of a second one.
  */
 async setSessionTarget(address:{hostId:string;harness:string;nativeSessionId:string},target:FleetSessionTarget):Promise<FleetSessionTargetReceipt>{
  const cwd=target.cwd??'';
  const canonical=this.canonicalHost(address.hostId);
  if(!canonical||!fleetHarnesses.includes(address.harness as any)||!validText(address.nativeSessionId,512))
   return {state:'unsupported',hostId:address.hostId,cwd,reason:'fleet_session_invalid'};
  const node=this.cache.get(canonical);
  if(node&&!['ready','metadata_only'].includes(node.host.state))
   return {state:'unreachable',hostId:canonical,cwd,reason:node.host.reason??'host_unavailable'};
  const requestedHost=target.hostId?normalizeHostId(target.hostId,canonical):canonical;
  if(!this.transport(canonical).requestSession)return {state:'unsupported',hostId:requestedHost,cwd,reason:'fleet_session_control_unavailable'};
  try{
   const response=await this.requestSession({hostId:canonical,harness:address.harness,nativeSessionId:address.nativeSessionId},{operation:'set-target',hostId:requestedHost,...(target.cwd?{cwd:target.cwd}:{})});
   const body=record(response.body);
   if(response.status===200)return {state:body?.state==='unchanged'?'unchanged':'updated',hostId:typeof body?.hostId==='string'?body.hostId:requestedHost,cwd:typeof body?.cwd==='string'?body.cwd:cwd};
   if(response.status===502)return {state:'unreachable',hostId:requestedHost,cwd,reason:'host_unreachable'};
   return {state:'unsupported',hostId:requestedHost,cwd,reason:'owner_target_route_unavailable'};
  }catch(error){
   return {state:'unreachable',hostId:requestedHost,cwd,reason:error instanceof Error?error.message.slice(0,96):'fleet_target_unreachable'};
  }
 }
 get browserScopeKey(){return createHash('sha256').update(JSON.stringify([this.deps.scope.profileId,this.deps.scope.userId])).digest('hex');}
 /** Browser directory pages are independent of the compact agent-discovery window. */
 async inventory(options:{hostId?:string;cursors?:Record<string,string>;limit?:number}={}):Promise<{hosts:FleetHost[];pages:Array<SessionInventoryPage&{reason?:string}>;scopeKey:string}>{
  const limit=options.limit??100;
  if(!Number.isInteger(limit)||limit<1||limit>100)throw new Error('inventory_page_limit');
  if(options.hostId&&!this.deps.hosts.some(h=>h.hostId===options.hostId))throw new Error('inventory_host_invalid');
  for(const [host,cursor]of Object.entries(options.cursors??{}))if(!this.deps.hosts.some(h=>h.hostId===host)||typeof cursor!=='string'||cursor.length>2048||!/^[A-Za-z0-9_-]+$/.test(cursor))throw new Error('inventory_cursor_invalid');
  if(options.hostId)await this.selectedHost(options.hostId);
  const view=await this.snapshot();const selected=view.hosts.filter(h=>(!options.hostId||h.hostId===options.hostId)&&(!options.cursors||Object.prototype.hasOwnProperty.call(options.cursors,h.hostId)));
  const pages=new Map<string,SessionInventoryPage&{reason?:string}>();let next=0;
  await Promise.all(Array.from({length:3},async()=>{for(;;){const host=selected[next++];if(!host)return;
   const empty=(reason:string):SessionInventoryPage&{reason:string}=>({hostId:host.hostId,sessions:[],nextCursor:null,observedAt:null,warming:false,partial:true,total:0,reason});
   const cached=this.cache.get(host.hostId),transport=this.transport(host.hostId),readSessionPage=transport.readSessionPage?.bind(transport);
   if(!cached?.inventorySupported||!readSessionPage||!['ready','metadata_only'].includes(host.state)){pages.set(host.hostId,empty(host.reason??'inventory_page_not_registered'));continue;}
   try{
    const cursor=options.cursors?.[host.hostId];
    const overlay=cursor?[]:cached.sessions.slice(0,Math.max(0,limit-1));
    const nativeLimit=limit-overlay.length;
    const page=await this.inventoryPage(cached,cursor,limit,async()=>{
    const raw=unwrapResult(await this.bounded(readSessionPage(cached.target,cursor,nativeLimit),this.now()+(this.deps.readDeadlineMs??10000)));
    if(raw.hostId!==host.hostId||!Array.isArray(raw.sessions)||raw.sessions.length>nativeLimit||raw.nextCursor!==null&&(typeof raw.nextCursor!=='string'||raw.nextCursor.length>2048||!/^[A-Za-z0-9_-]+$/.test(raw.nextCursor))||raw.observedAt!==null&&(typeof raw.observedAt!=='string'||raw.observedAt.length>64||!Number.isFinite(Date.parse(raw.observedAt))))throw new Error('inventory_page_invalid');
    const sessions=new Map<string,InventorySession>();let partial=raw.partial!==false||raw.warming!==false;
    for(const row of raw.sessions){const s=projectPeerSession(row,host.hostId);if(!s){partial=true;continue;}
     let parentAddress:InventorySession['parentAddress'];
     if(row.parentAddress){try{if(row.parentAddress.hostId!==host.hostId||typeof row.parentAddress.harness!=='string'||typeof row.parentAddress.nativeSessionId!=='string')throw new Error();addressKey(row.parentAddress);parentAddress={hostId:host.hostId,harness:row.parentAddress.harness,nativeSessionId:row.parentAddress.nativeSessionId};}catch{partial=true;}}
     sessions.set(addressKey(s.address),{...s,...(parentAddress?{parentAddress}:{})});
    }
    // Include fresh compact IDs absent from the full persisted catalog (allocated empty threads).
    for(const s of overlay)if(!sessions.has(addressKey(s.address)))sessions.set(addressKey(s.address),s);
    if(!cursor&&cached.sessions.length>overlay.length)partial=true;
    return {hostId:host.hostId,sessions:[...sessions.values()],nextCursor:raw.nextCursor as string|null,observedAt:raw.observedAt as string|null,warming:raw.warming===true,partial,total:Number.isSafeInteger(raw.total)&&Number(raw.total)>=0?Number(raw.total):raw.sessions.length};
    });pages.set(host.hostId,page);
   }catch(e){pages.set(host.hostId,empty(e instanceof Error?e.message.slice(0,96):'inventory_read_failed'));}
  }}));
  return {hosts:selected,pages:selected.map(h=>pages.get(h.hostId)!),scopeKey:this.browserScopeKey};
 }
 private now(){return (this.deps.now??Date.now)();}
 private async selectedHost(hostId:string,requestId?:string):Promise<void>{
  if(!this.deps.rustCore)return; // Existing configured-source behavior is unchanged until explicit wiring.
  const selected=await this.deps.rustCore.resolveHost(hostId,this.deps.hosts.map(h=>h.hostId),requestId);
  if(selected!==hostId)throw new Error('rust_core_route_unverified'); // Never retarget an accepted intent.
 }
 private transport(hostId:string){let t=this.transports.get(hostId);if(!t){t=this.deps.transportFactory({...this.deps.scope,hostId,...(this.deps.credentialGeneration?{credentialGeneration:this.deps.credentialGeneration}:{})});this.transports.set(hostId,t);}return t;}
 private async bounded<T>(operation:Promise<T>,deadline:number,limitMs=this.deps.readDeadlineMs??10000):Promise<T>{
  let timer:ReturnType<typeof setTimeout>|undefined;
  try{return await Promise.race([operation,new Promise<never>((_,reject)=>{timer=setTimeout(()=>reject(new Error('fleet_read_deadline')),Math.max(1,Math.min(limitMs,deadline-this.now())));})]);}finally{if(timer)clearTimeout(timer);}
 }
 async snapshot(options:{hostId?:string;limit?:number;refresh?:boolean}={}):Promise<FleetView>{
  const limit=options.limit??12;
  if(!Number.isInteger(limit)||limit<1||limit>12)throw new Error('Fleet limit must be 1..12');
  if(options.hostId&&!this.deps.hosts.some(h=>h.hostId===options.hostId))throw new Error('Unknown fleet host');
  if(options.hostId)await this.selectedHost(options.hostId);
  // Sharing only within this immutable profile/user scope. Each request applies its own output window.
  let all:FleetView;
  if(options.refresh&&options.hostId)all=await this.refresh(options.hostId);
  else if(!options.refresh&&this.lastReadAt!==null&&this.now()-this.lastReadAt<(this.deps.ttlMs??60000)&&[...this.cache.values()].every(r=>!['ready','metadata_only'].includes(r.host.state)||(r.host.expiresAt??0)>this.now())){
   all=this.memoryView();
  }else if(!options.refresh&&this.staleServeMs>0&&await this.staleSnapshot()){
   // Serve the recent snapshot instantly and refresh in the background: an
   // open browser must never wait for the slow fleet discovery again — not
   // even behind a discovery that is already running for another caller.
   if(!this.pending)this.pending=this.refresh().finally(()=>{this.pending=undefined;});
   all=this.memoryView();
  }else if(this.pending)all=await this.pending;
  else{this.pending=this.refresh().finally(()=>{this.pending=undefined;});all=await this.pending;}
  const hosts=all.hosts.filter(h=>!options.hostId||h.hostId===options.hostId);
  const sessions=all.sessions.filter(s=>!options.hostId||s.address.hostId===options.hostId);
  const limited=all.limited||sessions.length>limit;
  return {hosts,sessions:options.hostId?sessions.slice(0,limit):fairWindow(sessions,hosts.map(h=>h.hostId),limit),limited,complete:!limited&&hosts.every(h=>this.cache.get(h.hostId)?.complete===true&&h.state==='ready')};
 }
 private async refresh(selectedHostId?:string):Promise<FleetView>{
  const revision=++this.readRevision;
  const deadline=this.now()+(this.deps.discoveryDeadlineMs??45000);let registry:Record<string,unknown>[]=[];let registryFailed=false;
  try{const r=unwrapResult(await this.bounded(this.transport(this.deps.hosts[0]!.hostId).discover(),deadline));if(!Array.isArray(r.servers)||r.servers.length>256)throw new Error('fleet_registry_invalid');registry=r.servers.filter(v=>v&&typeof v==='object');}catch{registryFailed=true;}
  const results=new Map<string,Cached>();let next=0;
  const queried=this.deps.hosts.filter(h=>!selectedHostId||h.hostId===selectedHostId);
  await Promise.all(Array.from({length:3},async()=>{for(;;){const definition=queried[next++];if(!definition)return;
   const {hostId}=definition;
   // A host another session leads is offline for our fleet: its own registry
   // entry may still say online, and that truth is not ours to publish.
   if(definition.offline){results.set(hostId,{revision,host:{...definition,state:'offline',fetchedAt:null,expiresAt:null,generation:null,createHarnesses:[],reason:definition.offlineReason??'offline_by_owner'},sessions:[],complete:false,limited:false,target:''});continue;}
   const shell=registry.find(r=>r.server_id===`shell:${hostId}`);
   const peers=registry.filter(r=>r.kind==='child_mcp'&&typeof r.server_id==='string'&&r.server_id.startsWith(`mcp:shell:${hostId}:`));
   const peer=peers.find(r=>/^(AgentHerder|agent-herder)$/i.test(String(r.server_id).split(':').at(-1)!))??peers.find(r=>/HarnessMesh/i.test(String(r.server_id).split(':').at(-1)!));
   const unavailable=(reason:string,state:FleetHost['state']='unavailable'):Cached=>{
    const old=this.cache.get(hostId);
    // Failure/missing peer does not advance freshness or preserve control capability.
    if(old)return {...old,revision,complete:false,host:{...old.host,state:'stale',createHarnesses:[],reason},sessions:old.sessions};
    return {revision,host:{...definition,state,fetchedAt:null,expiresAt:null,generation:null,createHarnesses:[],reason},sessions:[],complete:false,limited:false,target:''};
   };
   // Published child health can lag its online parent by a full heartbeat interval.
   // Probe only a registered failed/offline child under a proven online parent;
   // readiness and control still require the bounded native identity/snapshot below.
   const configuredDirectProbe=shell?.status==='configured'&&peer?.status==='configured';
   const staleChildProbe=shell?.status==='online'&&['failed','offline'].includes(String(peer?.status));
   const parentUnavailable=!!shell&&shell.status!=='online'&&!configuredDirectProbe;
   if(registryFailed||!peer||parentUnavailable||peer.status!=='online'&&!staleChildProbe&&!configuredDirectProbe){results.set(hostId,unavailable(registryFailed?'registry_read_failed':shell?.status==='offline'?'host_offline':parentUnavailable?'host_unavailable':!peer?'local_herder_not_registered':'local_herder_offline',shell?.status==='offline'?'offline':'unavailable'));continue;}
   try{
    const target=String(peer.server_id),transport=this.transport(hostId);
    const schema=unwrapResult(await this.bounded(transport.schema(target),deadline));
    const tools=Array.isArray(schema.tools)?schema.tools as {name:string}[]:[];
    const full=tools.some(t=>t.name==='fleet_node_info');
    let info:Record<string,unknown>={};
    if(full){info=unwrapResult(await this.bounded(transport.call(target,'fleet_node_info',{}),deadline));
     if(info.hostId!==hostId||definition.nativeUser&&info.nativeUser!==definition.nativeUser)throw new Error('native_owner_identity_mismatch');
    }
    if(!tools.some(t=>t.name==='mesh_snapshot'))throw new Error('snapshot_capability_missing');
    const raw=unwrapResult(await this.bounded(transport.call(target,'mesh_snapshot',{limit:12}),deadline));
    if(raw.hostId!==hostId||!Array.isArray(raw.sessions))throw new Error('native_snapshot_identity_mismatch');
    const sessions:FleetSession[]=[];let partial=false;
    for(const row of raw.sessions.slice(0,12)){const s=projectPeerSession(row,hostId);if(s)sessions.push({...s,key:addressKey(s.address)});else partial=true;}
    const limited=raw.sessions.length>12||raw.limited===true;
    const createHarnesses=full&&tools.some(t=>t.name==='create_session')?fleetHarnesses.filter(h=>Array.isArray(info.createHarnesses)&&info.createHarnesses.includes(h)):[];
    const at=this.now();results.set(hostId,{revision,target,sessions,limited,inventorySupported:tools.some(t=>t.name==='fleet_session_page'),complete:full&&raw.complete===true&&!partial&&!limited,host:{...definition,state:full?'ready':'metadata_only',fetchedAt:at,expiresAt:at+(this.deps.ttlMs??60000),generation:Number.isSafeInteger(info.generation)?info.generation as number:null,createHarnesses,...(!full?{reason:'local_control_not_registered'}:partial?{reason:'invalid_peer_session'}:{})}});
   }catch(e){results.set(hostId,unavailable(e instanceof Error?e.message.slice(0,96):'fleet_read_failed'));}
  }}));
  // Atomic publish; timed-out reads have no callback that can mutate the cache.
  const expire=(r:Cached):Cached=>['ready','metadata_only'].includes(r.host.state)&&(r.host.expiresAt??0)<=this.now()?{...r,complete:false,host:{...r.host,state:'stale',createHarnesses:[],reason:'metadata_expired'}}:r;
  for(const [hostId,result]of results){const prior=this.cache.get(hostId);if(!prior||prior.revision<=result.revision)this.cache.set(hostId,expire(result));}
  for(const [hostId,entry]of this.cache)this.cache.set(hostId,expire(entry));
  if(!selectedHostId){this.lastReadAt=this.now();this.startWarmLoop();void this.persistSnapshot();}
  const ordered=queried.map(h=>this.cache.get(h.hostId)!);
  return {hosts:ordered.map(r=>r.host),sessions:ordered.flatMap(r=>r.sessions),complete:ordered.every(r=>r.complete),limited:ordered.some(r=>r.limited)};
 }
 /** The current in-memory view without any discovery: what browsers and agents keep re-reading while it is fresh enough. */
 private memoryView():FleetView{
  const entries=this.deps.hosts.map(h=>this.cache.get(h.hostId)).filter((r):r is Cached=>!!r);
  return {hosts:entries.map(r=>r.host),sessions:entries.flatMap(r=>r.sessions),complete:entries.length===this.deps.hosts.length&&entries.every(r=>r.complete),limited:entries.some(r=>r.limited)};
 }
 /** True when a recent-enough snapshot exists in memory or on disk: the caller answers instantly and one background refresh updates it. */
 private async staleSnapshot():Promise<boolean>{
  if(this.staleSnapshotUsable())return true;
  return await this.hydrateDiskSnapshot();
 }
 private staleSnapshotUsable():boolean{
  if(!this.cache.size)return false;
  const freshest=[...this.cache.values()].reduce((at,r)=>Math.max(at,r.host.fetchedAt??0),0);
  return freshest>0&&this.now()-freshest<this.staleServeMs;
 }
 /** Hydrate the memory cache from the durable display cache once per process: after a restart the first browser open answers from disk immediately. */
 private hydrateDiskSnapshot():Promise<boolean>{
  this.diskHydrating??=(async()=>{
   if(this.diskHydrated)return;this.diskHydrated=true;
   const disk=this.diskCache;if(!disk)return;
   try{
    const record=await disk.readSnapshot(this.browserScopeKey);
    if(record?.version!==1||!Array.isArray(record.hosts)||!record.hosts.length)return;
    const savedAt=Number.isFinite(record.savedAt)?record.savedAt:0;
    if(!savedAt||this.now()-savedAt>=this.staleServeMs)return;
    const revision=this.readRevision;
    for(const bundle of record.hosts){
     if(!bundle||!bundle.host||typeof bundle.host.hostId!=='string'||!this.deps.hosts.some(h=>h.hostId===bundle.host.hostId)||!Array.isArray(bundle.sessions))continue;
     this.cache.set(bundle.host.hostId,{revision,host:bundle.host,sessions:bundle.sessions,complete:bundle.complete===true,limited:bundle.limited===true,target:typeof bundle.target==='string'?bundle.target:'',...(bundle.inventorySupported===true?{inventorySupported:true}:{})});
    }
    this.lastReadAt=savedAt;
   }catch{/* a corrupt or missing record starts from a live refresh */}
  })();
  return this.diskHydrating.then(()=>this.staleSnapshotUsable());
 }
 /** Keep the fleet snapshot and the first inventory pages warm in the background so an opening browser never waits for a cold discovery. */
 private startWarmLoop():void{
  if(this.warmTimer||!this.deps.warmIntervalMs)return;
  this.warmTimer=setInterval(()=>{void this.warmup().catch(()=>undefined);},this.deps.warmIntervalMs);
  this.warmTimer.unref?.();
 }
 private async warmup():Promise<void>{
  if(this.warming)return;this.warming=true;
  try{
   if(!this.pending)this.pending=this.refresh().finally(()=>{this.pending=undefined;});
   await this.pending;
   await this.inventory({});
  }catch{/* the last known data stays served; the next cycle retries */}
  finally{this.warming=false;}
 }
 /** Persist the published snapshot for this scope: after a restart the first browser open answers from disk while the background refresh runs. */
 private async persistSnapshot():Promise<void>{
  const disk=this.diskCache;if(!disk)return;
  const entries=this.deps.hosts.map(h=>this.cache.get(h.hostId)).filter((r):r is Cached=>!!r);
  if(!entries.length)return;
  const record:FleetDiskSnapshotRecord={version:1,savedAt:this.now(),hosts:entries.map(r=>({host:r.host,sessions:r.sessions,complete:r.complete,limited:r.limited,target:r.target,...(r.inventorySupported!==undefined?{inventorySupported:r.inventorySupported}:{})}))};
  await disk.writeSnapshot(this.browserScopeKey,record).catch(()=>undefined);
 }
 async create(request:FleetCreateRequest):Promise<FleetCreateReceipt>{
  const reject=(reason:string,retryable=true):FleetCreateReceipt=>({state:'not_attempted',inputId:request.inputId,retryable,reason});
  if(!this.journal)return reject('durable_create_journal_not_configured',false);
  if((request.serviceTier!==undefined||request.reasoningEffort!==undefined)&&request.harness!=='codex')return reject('service_tier_codex_only',false);
  if(request.serviceTier!==undefined&&request.serviceTier!=='normal'&&request.serviceTier!=='fast')return reject('invalid_service_tier',false);
  if(!this.deps.hosts.some(h=>h.hostId===request.hostId)||!fleetHarnesses.includes(request.harness)||!validText(request.inputId,256)||!validText(request.name,128)||!validText(request.cwd,4096)||!absolutePath(request.cwd)||request.model!==undefined&&!validText(request.model,128)||request.project!==undefined&&!validText(request.project,512))return reject('invalid_create_request',false);
  return this.journal.once(request,async()=>{
   try{await this.snapshot({hostId:request.hostId,refresh:true});}catch{return reject('native_preflight_read_failed');}
   const node=this.cache.get(request.hostId);
   if(!node||node.host.state!=='ready'||(node.host.expiresAt??0)<=this.now()||!node.host.createHarnesses.includes(request.harness))return reject('native_create_unavailable');
   // One mutation only. A lost response is durable UNKNOWN, even if the native process completes later.
   const peerInputId=createHash('sha256').update(JSON.stringify([this.deps.scope.profileId,this.deps.scope.userId,request.hostId,request.inputId])).digest('hex');
   const raw=unwrapResult(await this.bounded(this.transport(request.hostId).call(node.target,'create_session',{harness:request.harness,name:request.name,cwd:request.cwd,...(request.model?{model:request.model}:{}),...(request.harness==='codex'?taskOptions(request):{}),...(request.project!==undefined?{project:request.project}:{})},peerInputId),this.now()+(this.deps.createDeadlineMs??30000),this.deps.createDeadlineMs??30000));
   if(raw.inputId===peerInputId && raw.ok===false && raw.created===false && raw.state==='not_attempted' && raw.retryable===true && validText(raw.reason,1024))
    return reject(raw.reason);
   if(raw.ok===true&&raw.created===true&&raw.harness===request.harness&&typeof raw.sessionId==='string'&&validText(raw.sessionId,512)&&typeof raw.cwd==='string'&&validText(raw.cwd,4096)&&absolutePath(raw.cwd))return {state:'created',inputId:request.inputId,address:{hostId:request.hostId,harness:request.harness,nativeSessionId:raw.sessionId},launchCwd:raw.cwd,retryable:false};
   return {state:'unknown',inputId:request.inputId,retryable:false,reason:'native_creation_receipt_unverified'};
  });
 }
}
const validText=(s:unknown,n:number):s is string=>typeof s==='string'&&!!s.trim()&&s.length<=n&&!/[\x00-\x1f\x7f]/.test(s);
const record=(value:unknown):Record<string,any>|undefined=>value&&typeof value==='object'?value as Record<string,any>:undefined;
const absolutePath=(s:string)=>/^(\/|[A-Za-z]:[\\/]|\\\\)/.test(s);

function fairWindow(sessions:FleetSession[],hostIds:string[],limit:number):FleetSession[]{
 const groups=hostIds.map(id=>sessions.filter(s=>s.address.hostId===id));const result:FleetSession[]=[];
 for(let index=0;result.length<limit;index++){let added=false;for(const group of groups){const session=group[index];if(session&&result.length<limit){result.push(session);added=true;}}if(!added)break;}return result;
}
