import {meshDiscoveryTimeoutMs} from "./discovery-timeout.js";
import {assertRemoteCodexAdmission} from "../codex-quota-guard.js";
import {spawn} from 'node:child_process';
import {mkdirSync,lstatSync} from 'node:fs';
import {createHash} from 'node:crypto';
import {hostname,userInfo} from 'node:os';
import type {GptAdminTransport} from './gptadmin.js';
import type {DeliveryResponseResourceBinding} from '../mcp/delivery-response-resources.js';
import {FLEET_DIRECT_TOOLS} from './fleet-tool-allowlist.js';
import {meshDeliverySchema} from './delivery-schema.js';
import {isBrowserMeshHarness,unwrapResult} from './protocol.js';
import {supportsFleetChatDetails} from './fleet-contract.js';
import {FleetGptAdminTransport} from './fleet-gptadmin-transport.js';
import {meshFleetTarget,meshNodeOf,readFleetMeshBinding} from './fleet-mesh-binding.js';
/** Reuses owner-authorized fleet SSH, transporting HTTP to each existing singleton. Never starts MCP stdio or a native controller. */
export type DirectPeer={hostId:string;sshHost:string;sshPort?:number;nativeUser:string;port:number;python:string};
export class FleetDirectPreflightError extends Error {}
export const directFleetPeers:readonly DirectPeer[]=[
 {hostId:'roomhacker-server-100',sshHost:'192.168.2.100',nativeUser:'roomhacker',port:18787,python:'/usr/bin/python3'},
 {hostId:'server-44',sshHost:'192.168.2.5',nativeUser:'roomhacker',port:18791,python:'/usr/bin/python3'},
 {hostId:'roomhacker-server-88',sshHost:'192.168.2.75',nativeUser:'roomhacker',port:18791,python:'/usr/bin/python3'},
 {hostId:'mac-mini-2012.lan',sshHost:'192.168.2.4',nativeUser:'roomhacker',port:18789,python:'/usr/bin/python3'},
 // The Mac maintains this authenticated reverse route even when it leaves the LAN.
 {hostId:'MacBook-Pro-User.local',sshHost:'127.0.0.1',sshPort:2222,nativeUser:'user',port:18789,python:'/opt/homebrew/bin/python3'},
];
/** Reads the fleet injected into this process. An unusable value leaves the fleet empty: the process must never fall back to live neighbours. */
function injectedFleetPeers():readonly DirectPeer[]|undefined{
 const raw=process.env.AGENT_HERDER_FLEET_PEERS;
 if(raw===undefined||raw.trim()==="")return undefined;
 try{
  const parsed=JSON.parse(raw);
  if(!Array.isArray(parsed))throw new Error('fleet_peers_not_a_list');
  return parsed.map((entry:Partial<DirectPeer>)=>{
   if(typeof entry.hostId!=='string'||!entry.hostId.trim())throw new Error('fleet_peer_host_missing');
   if(typeof entry.sshHost!=='string'||!entry.sshHost.trim())throw new Error('fleet_peer_ssh_host_missing');
   if(typeof entry.nativeUser!=='string'||!entry.nativeUser.trim())throw new Error('fleet_peer_native_user_missing');
   if(!Number.isInteger(entry.port))throw new Error('fleet_peer_port_invalid');
   return {hostId:entry.hostId.trim(),sshHost:entry.sshHost.trim(),...(entry.sshPort===undefined?{}:{sshPort:entry.sshPort}),nativeUser:entry.nativeUser.trim(),port:entry.port as number,python:typeof entry.python==='string'&&entry.python.trim()?entry.python:'/usr/bin/python3'};
  });
 }catch(error){
  console.error(`[agent-herder] AGENT_HERDER_FLEET_PEERS is unusable (${error instanceof Error?error.message:String(error)}); the fleet stays empty`);
  return [];
 }
}
/** The fleet this process knows. An injected fleet replaces the installed one, so a unit test states its own topology instead of inheriting the live one. */
export function fleetPeers():readonly DirectPeer[]{
 const injected=injectedFleetPeers();
 return injected??directFleetPeers;
}
/** Reuse only authenticated exact-peer connections; idle masters expire in 30s. */
export function sshMultiplexOptions(peer:DirectPeer):string[]{
 const uid=process.getuid?.();if(uid===undefined)throw new Error('direct_control_owner_unavailable');
 const dir='/tmp/ah-direct-'+uid;
 try{mkdirSync(dir,{mode:0o700});}catch(error){if((error as NodeJS.ErrnoException).code!=='EEXIST')throw error;}
 const info=lstatSync(dir);if(!info.isDirectory()||info.isSymbolicLink()||info.uid!==uid||(info.mode&0o077)!==0)throw new Error('direct_control_directory_unverified');
 const key=createHash('sha256').update(JSON.stringify([peer.hostId,peer.sshHost,peer.sshPort??22,peer.nativeUser,hostname()])).digest('hex').slice(0,32);
 return ['-o','ControlMaster=auto','-o','ControlPersist=30','-o','ControlPath='+dir+'/'+key];
}
const quote=(s:string)=>"'"+s.replace(/'/g,"'\"'\"'")+"'";
// Return fixed codes only: peer stderr can contain private paths or request data.
const peerFailure=(stderr:string):string=>{
 if(/Host key verification failed|REMOTE HOST IDENTIFICATION HAS CHANGED/.test(stderr))return 'direct_ssh_host_key_unverified';
 if(stderr.includes('native_owner_identity_mismatch'))return 'native_owner_identity_mismatch';
 for(const reason of ['direct_mcp_credential_missing','direct_mcp_credential_unverified','direct_mcp_unauthorized','direct_mcp_forbidden','direct_mcp_http_error','direct_rpc_failed','direct_request_limit'])if(stderr.includes(reason))return reason;
 if(/ssh: connect to host .*Connection refused/.test(stderr))return 'direct_ssh_refused';
 if(/Connection timed out|Operation timed out/.test(stderr))return 'direct_ssh_connect_timeout';
 if(/ConnectionRefusedError|URLError.*Connection refused/.test(stderr))return 'direct_native_listener_unavailable';
 if(/TimeoutError: direct_deadline|RuntimeError: direct_deadline/.test(stderr))return 'direct_deadline';
 return 'direct_peer_unavailable';
};
const macSessionReadTimeoutMs=20_000;
const macSessionReadTools=new Set(['fleet_node_info','agent_info']);
const directRequestBytes=16*1024;
// Fits 2 MiB of originals in padded base64 plus the bounded delivery envelope.
const inlineDeliveryFrameBytes=3*1024*1024;
const bridge=String.raw`import sys,json,socket,pwd,os,time,urllib.request,urllib.parse,urllib.error,uuid,signal,stat,re,shlex,hashlib
inline_delivery=sys.argv[1:]==['--inline-delivery']
request_limit=3*1024*1024 if inline_delivery else 16*1024
body=sys.stdin.buffer.read(request_limit+1)
if len(body)>request_limit:raise RuntimeError('direct_request_limit')
r=json.loads(body)
if socket.gethostname()!=r['hostId'] or pwd.getpwuid(os.getuid()).pw_name!=r['nativeUser']:raise RuntimeError('native_owner_identity_mismatch')
if inline_delivery:
 params=r['params']
 arguments=params.get('arguments',{})
 target=arguments.get('target',{})
 files=arguments.get('attachments')
 if (r['method']!='tools/call' or params.get('name')!='deliver' or target.get('hostId')!=r['hostId']
     or target.get('harness') not in ('chatgpt','zai') or not isinstance(files,list) or not 1<=len(files)<=16):
  raise RuntimeError('direct_request_limit')
deadline=time.monotonic()+r['timeoutMs']/1000
def deadline_expired(signum,frame):raise TimeoutError('direct_deadline')
signal.signal(signal.SIGALRM,deadline_expired)
signal.setitimer(signal.ITIMER_REAL,r['timeoutMs']/1000)
class NoRedirect(urllib.request.HTTPRedirectHandler):
 def redirect_request(self,*args,**kwargs):return None
opener=urllib.request.build_opener(NoRedirect())
session=None
url='http://127.0.0.1:'+str(r['port'])+'/mcp'
bearer=None
def protected_read(path):
 fd=os.open(path,os.O_RDONLY|os.O_NOFOLLOW)
 with os.fdopen(fd,'r',encoding='utf8') as handle:
  proof=os.fstat(handle.fileno())
  if not stat.S_ISREG(proof.st_mode) or proof.st_uid!=os.geteuid() or proof.st_mode&0o077 or proof.st_size>65536:raise RuntimeError('direct_mcp_credential_unverified')
  content=handle.read(65537);after=os.fstat(handle.fileno())
  if (proof.st_dev,proof.st_ino,proof.st_size,proof.st_mtime_ns)!=(after.st_dev,after.st_ino,after.st_size,after.st_mtime_ns):raise RuntimeError('direct_mcp_credential_unverified')
 return content
def mcp_bearer():
 global bearer
 if bearer is not None:return bearer
 value=os.environ.get('AGENT_HERDER_HTTP_TOKEN','').strip()
 base=os.path.join(pwd.getpwuid(os.getuid()).pw_dir,'.config','agent-herder')
 if not value:
  try:
   content=protected_read(os.path.join(base,'herder.env'))
   for line in content.splitlines():
    match=re.fullmatch(r'\s*(?:export\s+)?AGENT_HERDER_HTTP_TOKEN\s*=\s*(.*?)\s*',line)
    if match:
     parts=shlex.split(match.group(1),comments=True,posix=True)
     if len(parts)!=1:raise RuntimeError('direct_mcp_credential_unverified')
     value=parts[0]
  except FileNotFoundError:raise RuntimeError('direct_mcp_credential_missing') from None
  except Exception:raise RuntimeError('direct_mcp_credential_unverified') from None
 # The file of the product can hold the fingerprint marker of the secret instead
 # of the raw value: the raw value lives in the protected secrets store of this
 # node, exactly as loadSecretEnvironment resolves it for the runtime itself.
 if value and re.fullmatch(r'sha256:[0-9a-f]{16}',value):
  try:
   store=json.loads(protected_read(os.path.join(base,'secrets.json')))
   secret=store.get('secrets',{}).get('AGENT_HERDER_HTTP_TOKEN') if isinstance(store,dict) else None
   if not isinstance(secret,str) or not secret:raise RuntimeError('direct_mcp_credential_missing')
   if 'sha256:'+hashlib.sha256(secret.encode()).hexdigest()[:16]!=value:raise RuntimeError('direct_mcp_credential_unverified')
   value=secret
  except RuntimeError:raise
  except FileNotFoundError:raise RuntimeError('direct_mcp_credential_missing') from None
  except Exception:raise RuntimeError('direct_mcp_credential_unverified') from None
 if not value:raise RuntimeError('direct_mcp_credential_missing')
 # One header value stays printable ASCII without whitespace; separators like
 # ':' occur in real tokens and are not a header injection.
 if len(value)>4096 or not re.fullmatch(r'[!-~]+',value):raise RuntimeError('direct_mcp_credential_unverified')
 bearer=value
 return bearer
def checked(value,identity):
 if not isinstance(value,dict) or value.get('id')!=identity:raise RuntimeError('direct_rpc_identity_mismatch')
 if value.get('error'):raise RuntimeError('direct_rpc_failed')
 return value
def rpc(method,params):
 global session
 identity=str(uuid.uuid4());headers={'Content-Type':'application/json','Accept':'application/json, text/event-stream','MCP-Protocol-Version':'2025-11-25'}
 headers['Authorization']='Bearer '+mcp_bearer()
 if session:headers['Mcp-Session-Id']=session
 data={'jsonrpc':'2.0','method':method,'params':params}
 if not method.startswith('notifications/'):data['id']=identity
 remaining=deadline-time.monotonic()
 if remaining<=0:raise RuntimeError('direct_deadline')
 try:response=opener.open(urllib.request.Request(url,json.dumps(data).encode(),headers),timeout=remaining)
 except urllib.error.HTTPError as error:
  code=error.code;error.close()
  raise RuntimeError('direct_mcp_unauthorized' if code==401 else 'direct_mcp_forbidden' if code==403 else 'direct_mcp_http_error') from None
 with response:
  if method.startswith('notifications/'):return {}
  if method=='initialize':session=response.headers.get('Mcp-Session-Id')
  buf=b''
  while True:
   chunk=response.read1(4096)
   if not chunk:break
   buf+=chunk
   if len(buf)>1048576:raise RuntimeError('direct_response_limit')
   if 'text/event-stream' in response.headers.get('Content-Type',''):
    for raw_frame in buf.replace(b'\r\n',b'\n').split(b'\n\n')[:-1]:
     frame=raw_frame.decode('utf8')
     text='\n'.join(line[5:].lstrip() for line in frame.split('\n') if line.startswith('data:'))
     try:value=json.loads(text)
     except ValueError:continue
     if value.get('id')==identity:return checked(value,identity)
  value=json.loads(buf)
  return checked(value,identity)
# Exact read-only inventory path: reuse the existing owner API and materialized
# backend, avoiding per-query MCP initialization and native-provider discovery.
if r['method']=='tools/call' and r['params']=={'name':'list_active_sessions_local','arguments':{}}:
 path='/api/sessions/active?runtimeHostId='+urllib.parse.quote(r['hostId'],safe='')
 with opener.open(url[:-4]+path,timeout=max(.001,deadline-time.monotonic())) as response:body=response.read(1048577)
 if len(body)>1048576:raise RuntimeError('direct_response_limit')
 value=json.loads(body)
 if len(value.get('hosts',[]))!=1 or value['hosts'][0].get('hostId')!=r['hostId']:raise RuntimeError('native_owner_identity_mismatch')
 print(json.dumps(value));raise SystemExit(0)
if r['method']=='herder_runtime_probe':
 # Answer whether this node runs a herder runtime at all. A node that answers
 # and is not one cannot initiate a launch, so it needs no copy of the owner
 # state. A node that does not answer in time leaves the state unknown.
 # Authentication/transport/protocol failure is unknown, never proof that the
 # runtime does not exist. Let the transport return its fixed error code.
 rpc('initialize',{'protocolVersion':'2025-11-25','capabilities':{},'clientInfo':{'name':'herder-fleet-direct','version':'1'}})
 rpc('notifications/initialized',{})
 listed=rpc('tools/list',{})
 if not isinstance(listed.get('result',{}).get('tools'),list):raise RuntimeError('direct_rpc_failed')
 names=[t.get('name') for t in ((listed.get('result') or {}).get('tools') or []) if isinstance(t,dict)]
 print(json.dumps({'hasRuntime':True,'hasDisarmTool':'automation_disarm' in names,'tools':[n for n in names if isinstance(n,str)]}))
 raise SystemExit(0)
rpc('initialize',{'protocolVersion':'2025-11-25','capabilities':{},'clientInfo':{'name':'herder-fleet-direct','version':'1'}})
rpc('notifications/initialized',{})
if r['method']=='session/read':
 info=rpc('tools/call',{'name':'fleet_node_info','arguments':{}})
 info=json.loads(info['result']['content'][0]['text'])
 if info.get('hostId')!=r['hostId'] or info.get('nativeUser')!=r['nativeUser']:raise RuntimeError('native_owner_identity_mismatch')
 p=r['params'];path='/api/sessions/'+urllib.parse.quote(p['harness'],safe='')+'/'+urllib.parse.quote(p['sessionId'],safe='')+'/details?limit=50&quick=1'
 history_unavailable=False
 try:
  with opener.open(url[:-4]+path,timeout=max(.001,deadline-time.monotonic())) as response:body=response.read(1048577)
 except urllib.error.HTTPError as error:
  # A verified native session may have unavailable history. Never label that as empty.
  if error.code!=502:raise
  error.close();history_unavailable=True
  with opener.open(url[:-4]+path.split('/details?')[0],timeout=max(.001,deadline-time.monotonic())) as response:body=response.read(1048577)
 if len(body)>1048576:raise RuntimeError('direct_response_limit')
 details=json.loads(body);session=details['session']
 if history_unavailable or details.get('history',{}).get('source')=='unavailable':details['historyUnavailable']=True
 if session.get('id')!=p['sessionId'] or session.get('harness')!=p['harness'] or session.get('hostId',r['hostId'])!=r['hostId']:raise RuntimeError('native_session_identity_mismatch')
 print(json.dumps({'hostId':r['hostId'],'details':details}))
else:
 value=rpc(r['method'],r['params'])
 if value.get('error'):raise RuntimeError('direct_rpc_failed')
 print(json.dumps(value['result']))
`;
let sharedFleetTransport:GptAdminTransport|undefined;
/** The peer transport of the fleet that the native mesh operations work with. */
export function fleetDirectTransport():GptAdminTransport{
 if(!sharedFleetTransport)sharedFleetTransport=new FleetDirectTransport(fleetPeers().filter(peer=>peer.hostId!=="MacBook-Pro-User.local"));
 return sharedFleetTransport;
}
/**
 * The asks that only read what a node holds.
 *
 * A node that is down must not be paid for on every read: the fleet reads it
 * many times a minute and the read costs its full timeout every time. The
 * commands of the owner are never paused: a document that has to reach a node
 * always tries to reach it.
 */
const peerPollTools=new Set(['common_settings_read','common_settings_status','list_active_sessions_local','fleet_node_info']);
/** The first pause of a node that did not answer. */
const peerPauseBaseMs=15_000;
/** The longest pause of a node that keeps not answering. */
const peerPauseMaxMs=300_000;
type PeerAvailability={until:number;error:string;failures:number};
const peerAvailability=new Map<string,PeerAvailability>();
const peerAvailabilityKey=(peer:DirectPeer):string=>[peer.hostId,peer.sshHost,peer.sshPort??22,peer.port].join('|');
const isLocalPeer=(peer:DirectPeer):boolean=>peer.hostId===hostname()&&peer.nativeUser===userInfo().username;
/** Remember that the node did not answer, and for how long it is not asked again. */
function rememberPeerFailure(key:string,error:unknown):void{
 const message=error instanceof Error?error.message:String(error);
 // Only the fixed codes of the transport are remembered: the stderr of a peer
 // may hold private paths, and a pause must not keep them.
 if(!/^[a-z_]+$/.test(message))return;
 const previous=peerAvailability.get(key);
 const failures=(previous?.failures??0)+1;
 const pause=Math.min(peerPauseBaseMs*2**(failures-1),peerPauseMaxMs);
 peerAvailability.set(key,{until:Date.now()+pause,error:message,failures});
}
/** What is known about the availability of the node: the pause and the reason of the last failure. */
export function peerAvailabilityOf(hostId:string):{until:number;error:string;failures:number}|undefined{
 for(const [key,value] of peerAvailability)if(key.startsWith(hostId+'|'))return value;
 return undefined;
}
/** Forget what is known about the availability of the nodes: the pause is a thing of the runtime. */
export function resetPeerAvailability():void{peerAvailability.clear();}

/**
 * The mesh lane of the fleet: peer herders are reached through the hub relay
 * (GrepMesh/GPTAdmin, the same authenticated registry GrepMesh itself consumes)
 * instead of raising an SSH bridge to every machine on every fleet operation.
 * The local machine keeps its in-process bridge; a node without a verified
 * mesh binding keeps the documented SSH fallback path.
 */
export type FleetMeshTransportFactory=()=>Promise<GptAdminTransport|undefined>;
const defaultMeshTransportFactory:FleetMeshTransportFactory=async()=>{
 if(process.env.AGENT_HERDER_FLEET_TRANSPORT==='ssh')return undefined;
 const binding=await readFleetMeshBinding();
 if(!binding)return undefined;
 return new FleetGptAdminTransport({endpoint:binding.endpoint,headersProvider:()=>({...binding.headers}),readDeadlineMs:20_000});
};
let meshTransportFactory:FleetMeshTransportFactory=defaultMeshTransportFactory;
let sharedMeshTransport:GptAdminTransport|undefined|null;
/** Tests inject a stub mesh lane; production keeps the pinned binding factory. */
export function setFleetMeshTransportFactory(factory:FleetMeshTransportFactory):void{meshTransportFactory=factory;sharedMeshTransport=undefined;}
/** Restore the production mesh lane factory. */
export function resetFleetMeshTransportFactory():void{meshTransportFactory=defaultMeshTransportFactory;sharedMeshTransport=undefined;}
export class FleetDirectTransport implements GptAdminTransport {
 constructor(private readonly peers:readonly DirectPeer[]=fleetPeers(),private readonly deadlineMs=10000,private readonly meshLane?:GptAdminTransport|null){
  if(!peers.length||peers.length>5||new Set(peers.map(p=>p.hostId)).size!==peers.length)throw new Error('direct_peer_limit');
 }
 /** The mesh lane for a remote peer: undefined means the documented fallback path. */
 private async meshFor(peer:DirectPeer):Promise<GptAdminTransport|undefined>{
  // The local machine never leaves the process: its bridge answers directly.
  if(isLocalPeer(peer))return undefined;
  // An explicitly injected lane wins (tests); undefined keeps the shared pinned binding.
  if(this.meshLane!==undefined)return this.meshLane??undefined;
  if(sharedMeshTransport===null)return undefined;
  if(sharedMeshTransport)return sharedMeshTransport;
  const built=await meshTransportFactory().catch(()=>undefined);
  if(!built){sharedMeshTransport=null;return undefined;}
  return sharedMeshTransport=built;
 }
 private readDeadline(peer:DirectPeer,operation:'schema'|'probe'|'session'|'tool',tool?:string):number{
  const macRead=peer.hostId==='MacBook-Pro-User.local'&&(
   operation==='schema'||operation==='probe'||operation==='session'||(operation==='tool'&&macSessionReadTools.has(tool??''))
  );
  return macRead?Math.max(this.deadlineMs,macSessionReadTimeoutMs):this.deadlineMs;
 }
 async discover():Promise<unknown>{
  // The mesh lane publishes the real registry: the mesh node state of each
  // machine and its fleet child, projected onto the fleet's own host ids so
  // one machine has one name and the cabinet state machine is unchanged.
  for(const peer of this.peers){
   const mesh=await this.meshFor(peer).catch(()=>undefined);
   if(!mesh)continue;
   try{
    const registry=await mesh.discover() as {servers?:unknown};
    const servers=Array.isArray(registry?.servers)?registry!.servers as {server_id?:unknown;name?:unknown;status?:unknown;kind?:unknown}[]:undefined;
    if(!servers)break;
    const byId=new Map<string,{status?:unknown}>();
    for(const entry of servers)byId.set(String(entry?.server_id??entry?.name??''),entry as {status?:unknown});
    return {servers:this.peers.flatMap(p=>{
     const target=meshFleetTarget(p.hostId);
     const node=byId.get(`shell:${meshNodeOf(p.hostId)}`);
     const child=byId.get(target);
     return [
      {server_id:`shell:${p.hostId}`,kind:'virtual_shell',status:node?.status??'offline'},
      {server_id:`mcp:shell:${p.hostId}:AgentHerder`,kind:'child_mcp',status:child?.status??(node?.status==='online'?'failed':'offline')},
     ];})};
   }catch{/* The configured view below stays the honest fallback. */}
   break;
  }
  return {servers:this.peers.flatMap(p=>[{server_id:`shell:${p.hostId}`,kind:'virtual_shell',status:'configured'},{server_id:`mcp:shell:${p.hostId}:AgentHerder`,kind:'child_mcp',status:'configured'}])};
 }
 private peer(target:string){const p=this.peers.find(p=>target===`mcp:shell:${p.hostId}:AgentHerder`);if(!p)throw new Error('direct_target_not_authorized');return p;}
 private rpc(peer:DirectPeer,method:string,params:Record<string,unknown>,timeoutMs:number,inlineDelivery=false):Promise<unknown>{
  const request=JSON.stringify({...peer,method,params,timeoutMs});
  const bytes=Buffer.byteLength(request);
  if(bytes>(inlineDelivery?inlineDeliveryFrameBytes:directRequestBytes))throw new FleetDirectPreflightError('direct_request_limit');
  const local=peer.hostId===hostname()&&peer.nativeUser===userInfo().username;
  const executable=local?peer.python:'/usr/bin/ssh';
  const reverseVia100=peer.hostId==='MacBook-Pro-User.local'&&peer.sshHost==='127.0.0.1'&&hostname()!=='roomhacker-server-100';
  const pythonArgs=['-I','-S','-B','-c',bridge,...(bytes>directRequestBytes?['--inline-delivery']:[])];
  const args=local?pythonArgs:['-T',...sshMultiplexOptions(peer),'-o','BatchMode=yes','-o','StrictHostKeyChecking=yes','-o','ConnectTimeout=3','-o','ConnectionAttempts=1','-o','ServerAliveInterval=3','-o','ServerAliveCountMax=1',...(reverseVia100?['-J','roomhacker@192.168.2.100']:[]),...(peer.sshPort?['-p',String(peer.sshPort)]:[]),'-l',peer.nativeUser,peer.sshHost,[peer.python,...pythonArgs].map(quote).join(' ')];
  return new Promise((resolve,reject)=>{
   const child=spawn(executable,args,{stdio:['pipe','pipe','pipe']});let size=0;const chunks:Buffer[]=[];let failure:Error|undefined;let stderr='';
   const timer=setTimeout(()=>{failure=new Error('direct_deadline');child.kill('SIGKILL');},timeoutMs+500);
   child.stdout.on('data',(data:Buffer)=>{size+=data.length;if(size>1048576){failure=new Error('direct_response_limit');child.kill('SIGKILL');}else chunks.push(data);});
   child.stderr.on('data',(data:Buffer)=>{if(stderr.length<8192)stderr+=data.toString('utf8').slice(0,8192-stderr.length);});child.stdin.on('error',()=>{});child.on('error',()=>{clearTimeout(timer);reject(new Error('direct_peer_unavailable'));});
   child.on('close',(code,signal)=>{clearTimeout(timer);if(failure||code!==0)return reject(failure??new Error(signal==='SIGALRM'?'direct_deadline':peerFailure(stderr)));try{resolve(JSON.parse(Buffer.concat(chunks).toString('utf8')));}catch{reject(new Error('direct_response_invalid'));}});
   child.stdin.end(request);
  });
 }
 /** Ask a node whether it runs a herder runtime, and whether it has the owner lever tool. */
 async probeRuntime(target:string):Promise<{hasRuntime:boolean;hasDisarmTool?:boolean;reason?:string;tools?:string[]}>{
  const peer=this.peer(target);
  const mesh=await this.meshFor(peer).catch(()=>undefined);
  if(mesh){
   // Over the mesh the runtime probe is the child's own tool list.
   const schema=unwrapResult(await mesh.schema(meshFleetTarget(peer.hostId))) as {tools?:unknown};
   const tools=Array.isArray(schema?.tools)?(schema!.tools as {name?:unknown}[]).map(t=>String(t?.name??'')).filter(Boolean):[];
   if(!tools.length)throw new Error('direct_rpc_failed');
   return {hasRuntime:true,hasDisarmTool:tools.includes('automation_disarm'),tools};
  }
  return this.rpc(peer,'herder_runtime_probe',{},this.readDeadline(peer,'probe')) as Promise<{hasRuntime:boolean;hasDisarmTool?:boolean;reason?:string;tools?:string[]}>;
 }
 private sessionPeer(target:string,harness:string,sessionId:string):DirectPeer{
  // The validation of the caller's own arguments stays synchronous: a forged
  // target or session identity never becomes an async rejection.
  if(!(supportsFleetChatDetails(harness)||harness==='minimax-code')||typeof sessionId!=='string'||!sessionId||sessionId.length>512||/[\x00-\x1f\x7f]/.test(sessionId))throw new Error('direct_session_invalid');
  return this.peer(target);
 }
 readSessionDetails(target:string,harness:string,sessionId:string):Promise<unknown>{
  return this.ownerDetails(this.sessionPeer(target,harness,sessionId),harness,sessionId);
 }
 private ownerDetails(peer:DirectPeer,harness:string,sessionId:string):Promise<unknown>{
  return this.rpc(peer,'session/read',{harness,sessionId},this.readDeadline(peer,'session'));
 }
 readSession(target:string,harness:string,sessionId:string):Promise<unknown>{
  if(isBrowserMeshHarness(harness))return this.readSessionDetails(target,harness,sessionId);
  return this.readSessionOnPeer(this.sessionPeer(target,harness,sessionId),harness,sessionId);
 }
 private async readSessionOnPeer(peer:DirectPeer,harness:string,sessionId:string):Promise<unknown>{
  const mesh=await this.meshFor(peer).catch(()=>undefined);
  if(mesh){
   // The mesh lane answers the hub-lane session contract: verified node
   // identity, then the exact native session identity.
   const meshTarget=meshFleetTarget(peer.hostId);
   const info=unwrapResult(await mesh.call(meshTarget,'fleet_node_info',{})) as Record<string,unknown>;
   if(info.hostId!==peer.hostId)throw new Error('native_owner_identity_mismatch');
   const result=unwrapResult(await mesh.call(meshTarget,'agent_info',{sessionId,harness})) as {session?:Record<string,unknown>};
   const session=result?.session;
   if(!session)throw new Error('fleet_session_not_found');
   if(session.hostId!==peer.hostId)throw new Error('native_owner_identity_mismatch');
   if(session.id!==sessionId||session.harness!==harness)throw new Error('fleet_session_identity_mismatch');
   return result;
  }
  return this.ownerDetails(peer,harness,sessionId);
 }
 /** Read one exact response resource from the native owner MCP; never use caller-local jobs for a remote binding. */
 async readDeliveryResponseResource(target:string,binding:DeliveryResponseResourceBinding):Promise<unknown>{
  const peer=this.peer(target);
  for(const value of [binding.hostId,binding.harness,binding.sessionId,binding.jobId,binding.inputId]){
   if(typeof value!=='string'||!value||value.length>512||/[\x00-\x1f\x7f]/.test(value))throw new Error('direct_response_binding_invalid');
  }
  if(binding.hostId!==peer.hostId)throw new Error('direct_response_owner_mismatch');
  const uri=`herder://delivery-responses/${encodeURIComponent(binding.hostId)}/${encodeURIComponent(binding.harness)}/${encodeURIComponent(binding.sessionId)}/${encodeURIComponent(binding.jobId)}/${encodeURIComponent(binding.inputId)}`;
  return await this.rpc(peer,'resources/read',{uri},Math.max(this.deadlineMs,30_000));
 }
 readSessionPage(target:string,cursor?:string,limit=100):Promise<unknown>{return this.call(target,'fleet_session_page',{limit,...(cursor?{cursor}:{})});}
 schema(target:string):Promise<unknown>{
  // The exact-peer admission stays synchronous; only the read is async.
  return this.schemaOnPeer(this.peer(target));
 }
 private async schemaOnPeer(peer:DirectPeer):Promise<unknown>{
  const mesh=await this.meshFor(peer).catch(()=>undefined);
  if(mesh)return mesh.schema(meshFleetTarget(peer.hostId));
  return this.rpc(peer,'tools/list',{},this.readDeadline(peer,'schema'));
 }
 async call(target:string,tool:string,args:Record<string,unknown>,idempotencyKey?:string):Promise<unknown>{
  if(!FLEET_DIRECT_TOOLS.includes(tool))throw new Error('direct_tool_not_authorized');
  if((tool==='mesh_deliver' || tool==='deliver' && args.sender !== undefined)
    && (args.sender as any)?.hostId!==hostname())throw new FleetDirectPreflightError('direct_sender_host_mismatch');
  if(tool==='workspace_reserve' && (args.owner as any)?.hostId!==hostname())throw new Error('direct_sender_host_mismatch');
  // A stop writes the state of one native session of the peer itself, so an
  // explicit owning machine must be the machine the call really reaches.
  if(tool==='stop_agent' && typeof args.hostId==='string' && args.hostId!==this.peer(target).hostId)throw new Error('direct_stop_host_mismatch');
  // A rename writes the title of one native session of the peer itself, so
  // the peer must be the machine the call really reaches.
  if(tool==='rename_session' && typeof args.hostId==='string' && args.hostId!==this.peer(target).hostId)throw new Error('direct_rename_host_mismatch');
  const peer=this.peer(target);
  const key=peerAvailabilityKey(peer);
  // A node that is down is not asked again and again: the ask costs its full
  // timeout every time, and the fleet asks it many times a minute. The pause
  // grows with every failure and the reason of the last failure is kept, so
  // the node still fails in the words it failed before.
  if(peerPollTools.has(tool)&&!isLocalPeer(peer)){
   const known=peerAvailability.get(key);
   if(known&&Date.now()<known.until)throw new Error(known.error);
  }
  const mesh=await this.meshFor(peer).catch(()=>undefined);
  let inlineDelivery=false;
  if(!mesh&&tool==='deliver'&&Object.hasOwn(args,'attachments')){
   // A local refusal precedes SSH and can be bound to the caller's inputId.
   const parsed=meshDeliverySchema.safeParse(args);
   if(!parsed.success||parsed.data.sender.hostId!==hostname()||parsed.data.target.hostId!==peer.hostId
      ||(parsed.data.attachments?.length&&!isBrowserMeshHarness(parsed.data.target.harness))){
    const reason='direct_attachment_delivery_invalid';
    if(typeof args.inputId!=='string'||!args.inputId.trim()||args.inputId.length>256)throw new Error(reason);
    return {state:'not_attempted',inputId:args.inputId,retryable:false,reason};
   }
   args=parsed.data;
   inlineDelivery=Boolean(parsed.data.attachments?.length);
  }
  try{
   const result=await this.dispatch(peer,mesh,tool,args,inlineDelivery,idempotencyKey);
   peerAvailability.delete(key);
   return result;
  }catch(error){
   rememberPeerFailure(key,error);
   throw error;
  }
 }
 private async dispatch(peer:DirectPeer,mesh:GptAdminTransport|undefined,tool:string,args:Record<string,unknown>,inlineDelivery:boolean,idempotencyKey?:string):Promise<unknown>{
  if(mesh){
   // The mesh lane speaks the child tools directly: no SSH bridge, no
   // per-call python handshake, the hub relay owns the connection.
   const meshTarget=meshFleetTarget(peer.hostId);
   await assertRemoteCodexAdmission(tool,args,()=>mesh.call(meshTarget,'model_quotas',{}));
   if(tool==='create_session'){
    if(!idempotencyKey||!/^[a-f0-9]{64}$/.test(idempotencyKey))throw new Error('direct_create_identity_missing');
    return mesh.call(meshTarget,'create_session',{...args,variant:'fleet',inputId:idempotencyKey});
   }
   return mesh.call(meshTarget,tool,args);
  }
  await assertRemoteCodexAdmission(tool,args,()=>this.rpc(peer,'tools/call',{name:'model_quotas',arguments:{}},this.deadlineMs));
  if(tool==='create_session'){
   if(!idempotencyKey||!/^[a-f0-9]{64}$/.test(idempotencyKey))throw new Error('direct_create_identity_missing');
   return this.rpc(peer,'tools/call',{name:'create_session',arguments:{...args,variant:'fleet',inputId:idempotencyKey}},30000);
  }
  const readDeadline=this.readDeadline(peer,'tool',tool);
  return this.rpc(peer,'tools/call',{name:tool,arguments:args},tool==='mesh_snapshot'?Math.max(this.deadlineMs,meshDiscoveryTimeoutMs()+5000):readDeadline,inlineDelivery);
 }
}
