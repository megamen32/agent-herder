import {afterEach,beforeEach,describe,expect,it,vi} from 'vitest';
import {readFileSync} from 'node:fs';
import {createHash} from 'node:crypto';
import {EventEmitter} from 'node:events';
import {mkdtemp,rm} from 'node:fs/promises';
import {join} from 'node:path';
import type {IncomingMessage,ServerResponse} from 'node:http';
const state=vi.hoisted(()=>({home:'',spawns:[] as any[],reply:{} as Record<string,unknown>,mode:'ok',auth:false,host:'server-44',stderr:'',exitCode:255,exitSignal:undefined as string|undefined}));
vi.mock('../src/web/fleet-owner-auth.js',()=>({verifyFleetOwnerCookie:vi.fn(async()=>state.auth)}));
vi.mock('node:os',()=>({hostname:()=> state.host,userInfo:()=>({username:'roomhacker'}),homedir:()=>state.home,platform:()=> 'linux'}));
vi.mock('node:child_process',()=>({execFile:()=>{throw new Error('unexpected execFile in direct transport fixture');},spawn:(bin:string,args:string[])=>{
 const child=new EventEmitter() as any;
 child.stdout=new EventEmitter();child.stderr=new EventEmitter();child.kill=vi.fn(()=>queueMicrotask(()=>child.emit('close',137,'SIGKILL')));
 child.stdin=new EventEmitter();child.stdin.end=(body:string)=>{const parsed=JSON.parse(body);state.spawns.push({bin,args,body:parsed,child});queueMicrotask(()=>{if(state.mode==='exit'){state.stderr&&child.stderr.emit('data',Buffer.from(state.stderr));return child.emit('close',state.exitCode,state.exitSignal);}if(state.mode==='huge')child.stdout.emit('data',Buffer.alloc(1048577));else child.stdout.emit('data',Buffer.from(JSON.stringify(parsed.params?.name==='model_quotas'?{structuredContent:{checkedAt:new Date().toISOString(),providers:[{provider:'codex',state:'reported',checkedAt:new Date().toISOString(),details:{primary_used:10,secondary_used:10,allowed:true,limit_reached:false}}]}}:state.reply)));child.emit('close',0);});};
 return child;
}}));
import {FleetDirectTransport} from '../src/mesh/fleet-direct-transport.js';
import {isDirectOwnerRequest,createManagedFleetHttpGuard,createConfiguredFleetApiHandler} from '../src/web/fleet-wiring.js';
import {FleetCabinetService} from '../src/mesh/fleet-service.js';
import {createFleetApiHandler} from '../src/mesh/fleet-api.js';
import {registerFleetNodeTools} from '../src/mesh/fleet-node.js';
const peer={hostId:'roomhacker-server-88',sshHost:'192.168.2.75',nativeUser:'roomhacker',port:18791,python:'/usr/bin/python3'};
// The personal Mac answers through the authenticated reverse route of server-100.
const macPeer={hostId:'MacBook-Pro-User.local',sshHost:'127.0.0.1',sshPort:2222,nativeUser:'user',port:18789,python:'/opt/homebrew/bin/python3'};
// An empty state dir means the default quota policy: enabled, reserve 20%.
const POLICY_DIR='/tmp/herder-quota-policy-none';
beforeEach(async()=>{const {tmpdir}=await vi.importActual<typeof import('node:os')>('node:os');state.home=await mkdtemp(join(tmpdir(),'direct-'));state.spawns=[];state.reply={tools:[]};state.mode='ok';state.auth=false;state.host='server-44';state.stderr='';state.exitCode=255;state.exitSignal=undefined;vi.stubEnv('AGENT_HERDER_AUTOPILOT_STATE_DIR',POLICY_DIR);});
afterEach(async()=>{await rm(state.home,{recursive:true,force:true});vi.useRealTimers();vi.unstubAllEnvs();});
describe('operator cabinet owner history',()=>{
 function cabinet(){
  const mesh={discover:vi.fn(),schema:vi.fn(),call:vi.fn()};
  const direct=new FleetDirectTransport([peer],10000,mesh);
  const service=new FleetCabinetService({
   hosts:[{hostId:peer.hostId,nativeUser:peer.nativeUser,label:'QA owner'}],
   scope:{profileId:'fixture',userId:peer.nativeUser},transportFactory:()=>direct,
  });
  const handle=createFleetApiHandler(service);
  async function get(harness:string,sessionId:string,path='control'){
   const query=new URLSearchParams({hostId:peer.hostId,harness,sessionId,operation:'details'});
   const response={writeHead:vi.fn(),end:vi.fn()};
   await handle({method:'GET',url:'/api/fleet/'+path+'?'+query} as IncomingMessage,response as unknown as ServerResponse);
   return {status:response.writeHead.mock.calls[0][0],body:JSON.parse(response.end.mock.calls[0][0])};
  }
  return {service,get,mesh};
 }
 it.each([
  ['codex','qa-codex'],['opencode','ses_qa'],['chatgpt','chatgpt::qa%2Fchat'],['zai','zai::route%3Aqa'],
 ])('serves the exact %s owner history in the ordinary chat even with mesh metadata available',async(harness,id)=>{
  const {get,mesh}=cabinet();
  const details={session:{hostId:peer.hostId,harness,id},messages:[{role:'assistant',text:'OWNER_QA_REPLY',parts:[]}]};
  state.reply={hostId:peer.hostId,details};
  expect(await get(harness,id)).toEqual({status:200,body:{...details,readOnly:true}});
  expect(state.spawns.map(s=>s.body)).toEqual([expect.objectContaining({
   hostId:peer.hostId,nativeUser:peer.nativeUser,method:'session/read',params:{harness,sessionId:id},
  })]);
  if(harness==='chatgpt'||harness==='zai')expect(await get(harness,id,'session')).toEqual({status:200,body:state.reply});
  expect(mesh.call).not.toHaveBeenCalled();
 });
 it.each([
  ['envelope host','another-owner',{}],['session host',peer.hostId,{hostId:'another-owner'}],
  ['harness',peer.hostId,{harness:'chatgpt'}],['scoped id',peer.hostId,{id:'route:qa'}],
 ] as const)('withholds the entire history for a mismatched %s',async(_field,hostId,override)=>{
  const {get}=cabinet();
  const session={hostId:peer.hostId,harness:'zai',id:'zai::route%3Aqa'};
  state.reply={hostId,details:{session:{...session,...override},messages:[{text:'OTHER_HISTORY'}]}};
  const result=await get(session.harness,session.id);
  expect(result.status).toBe(502);
  expect(result.body).not.toHaveProperty('messages');
  expect(JSON.stringify(result.body)).not.toContain('OTHER_HISTORY');
 });
 it('keeps unavailable owner history distinguishable from an empty chat',async()=>{
  const {get}=cabinet();
  const session={id:'qa',harness:'codex'};
  const details={session,historyUnavailable:true};
  state.reply={hostId:peer.hostId,details};
  expect(await get('codex','qa')).toEqual({status:200,body:{...details,readOnly:true}});
  state.reply={hostId:peer.hostId,details:{session,messages:[]}};
  expect(await get('codex','qa')).toEqual({status:200,body:{session,messages:[],readOnly:true}});
  state.reply={hostId:peer.hostId,details:{session}};
  expect((await get('codex','qa')).status).toBe(502);
 });
 it.each(['codex','chatgpt','zai'])('does not dispatch control operations or enable target changes for %s',async harness=>{
  const {service,mesh}=cabinet();
  const address={hostId:peer.hostId,harness,nativeSessionId:'qa'};
  for(const operation of ['message','stop','resume','set-target','message-status'] as const){
   await expect(service.requestSession(address,{operation,inputId:'qa',message:'fixture',cwd:'/qa'})).rejects.toThrow();
  }
  expect((await service.setSessionTarget(address,{hostId:peer.hostId,cwd:'/qa'})).state).toBe('unsupported');
  expect(state.spawns).toHaveLength(0);
  expect(mesh.call).not.toHaveBeenCalled();
 });
});
describe('owner direct route local logic only',()=>{
 it('keeps personal Mac in native discovery while workspace mutation scope stays separate',()=>{
  const entry=readFileSync(new URL('../src/index.ts',import.meta.url),'utf8');
  expect(entry).toContain('registerHarnessMeshTools(server, { adapters, gptadmin: new FleetDirectTransport(fleetPeers())');
  expect(entry).toContain('registerWorkspaceTools(server, { transport: workspaceTransport, locateTransport: new FleetDirectTransport(fleetPeers()) })');
  expect(entry).toContain('fleetPeers().filter(peer => peer.hostId !== "MacBook-Pro-User.local")');
 });
 it('gives a native snapshot thirty seconds plus transport margin',async()=>{
  await new FleetDirectTransport([peer]).call('mcp:shell:roomhacker-server-88:AgentHerder','mesh_snapshot',{limit:1});
  expect(state.spawns[0].body.timeoutMs).toBe(35000);
 });
 it('allows a read-only MiniMax session on the existing verified peer route',async()=>{
  await new FleetDirectTransport([peer]).readSession('mcp:shell:roomhacker-server-88:AgentHerder','minimax-code','mvs_existing');
  expect(state.spawns[0].body).toMatchObject({method:'session/read',params:{harness:'minimax-code',sessionId:'mvs_existing'}});
 });
 it('allows only the exact owner queue controls and owner job read on the existing peer route',async()=>{
  const t=new FleetDirectTransport([peer]);const target='mcp:shell:roomhacker-server-88:AgentHerder';
  await t.call(target,'session_queue_processing_get',{hostId:'roomhacker-server-88',harness:'zcode',sessionId:'z-session'});
  await t.call(target,'session_queue_processing_resume',{hostId:'roomhacker-server-88',harness:'zcode',sessionId:'z-session',inputId:'resume-once',expectedRevision:7});
  await t.call(target,'job_get',{jobId:'job_exact'});
  expect(state.spawns.map(call=>call.body.params?.name)).toEqual(['session_queue_processing_get','session_queue_processing_resume','job_get']);
  await expect(t.call(target,'session_queue_processing_force',{})).rejects.toThrow('direct_tool_not_authorized');
  expect(state.spawns).toHaveLength(3);
 });
 it('reads a delivery response resource only from the exact owner peer',async()=>{
  const t=new FleetDirectTransport([peer]);const target='mcp:shell:roomhacker-server-88:AgentHerder';
  const binding={hostId:peer.hostId,harness:'minimax-code',sessionId:'mvs_exact',jobId:'job_exact',inputId:'input_exact'};
  const uri='herder://delivery-responses/roomhacker-server-88/minimax-code/mvs_exact/job_exact/input_exact';
  state.reply={contents:[{uri,text:'{"jobId":"job_exact"}',mimeType:'application/json'}]};
  await t.readDeliveryResponseResource(target,binding);
  expect(state.spawns[0].body).toMatchObject({method:'resources/read',params:{uri}});
  await expect(t.readDeliveryResponseResource(target,{...binding,hostId:'server-44'})).rejects.toThrow('direct_response_owner_mismatch');
  expect(state.spawns).toHaveLength(1);
 });
 // Focused integration expected1s/max3s: roaming Mac must use the authenticated canonical reverse route, never its LAN IP.
 it.each(['roomhacker-server-100','server-44'])('routes Mac through the existing server100 reverse SSH from %s',async(host)=>{
  state.host=host;await new FleetDirectTransport([macPeer]).call('mcp:shell:MacBook-Pro-User.local:AgentHerder','fleet_node_info',{});
  const call=state.spawns[0];expect(call.args).toEqual(expect.arrayContaining(['-p','2222','127.0.0.1','StrictHostKeyChecking=yes','BatchMode=yes']));expect(call.args).not.toContain('192.168.2.8');expect(call.body.hostId).toBe('MacBook-Pro-User.local');expect(call.body.nativeUser).toBe('user');
  if(host==='server-44')expect(call.args).toEqual(expect.arrayContaining(['-J','roomhacker@192.168.2.100']));else expect(call.args).not.toContain('-J');
 });

 it('configured routes never claim discovered health; real peer identity/snapshot is still required',async()=>{
  const t=new FleetDirectTransport([peer]);const r=await t.discover() as any;expect(r.servers.every((p:any)=>p.status==='configured')).toBe(true);expect(state.spawns).toHaveLength(0);
 });
 it('uses existing authenticated SSH and peer loopback HTTP without shell interpolation of user args',async()=>{
  const t=new FleetDirectTransport([peer]);await t.call('mcp:shell:roomhacker-server-88:AgentHerder','mesh_snapshot',{limit:3,name:'$(touch stolen)'});
  const s=state.spawns[0];expect(s.bin).toBe('/usr/bin/ssh');expect(s.args).toContain('StrictHostKeyChecking=yes');expect(s.args.join(' ')).not.toContain('$(touch stolen)');expect(s.body.params.arguments.name).toBe('$(touch stolen)');expect(s.args.join(' ')).toContain('http://127.0.0.1:');expect(s.args.join(' ')).not.toContain('dist/index.js');
 });
 it('cannot route arbitrary hosts or native tools',async()=>{
  const t=new FleetDirectTransport([peer]);expect(()=>t.schema('mcp:shell:foreign:AgentHerder')).toThrow('direct_target');await expect(t.call('mcp:shell:roomhacker-server-88:AgentHerder','shell_exec',{})).rejects.toThrow('direct_tool');
 });
 it('routes bounded mesh and workspace calls without allowing forged source hosts',async()=>{
  const t=new FleetDirectTransport([peer]);
  await t.call('mcp:shell:roomhacker-server-88:AgentHerder','workspace_probe',{cwd:'/repo'});
  await t.call('mcp:shell:roomhacker-server-88:AgentHerder','mesh_deliver',{sender:{hostId:state.host},inputId:'once'});
  expect(state.spawns.at(-1).body.params.name).toBe('mesh_deliver');
  await expect(t.call('mcp:shell:roomhacker-server-88:AgentHerder','mesh_deliver',{sender:{hostId:'forged'}})).rejects.toThrow('direct_sender_host_mismatch');
  await expect(t.call('mcp:shell:roomhacker-server-88:AgentHerder','workspace_reserve',{owner:{hostId:'forged'}})).rejects.toThrow('direct_sender_host_mismatch');
  // The consolidated fleet wire names carry the same exact-peer guards.
  await expect(t.call('mcp:shell:roomhacker-server-88:AgentHerder','stop_agent',{sessionId:'s',harness:'codex',hostId:'foreign'})).rejects.toThrow('direct_stop_host_mismatch');
  await expect(t.call('mcp:shell:roomhacker-server-88:AgentHerder','rename_session',{sessionId:'s',harness:'codex',hostId:'foreign'})).rejects.toThrow('direct_rename_host_mismatch');
 });
 it('allows an explicit exact-host read of one native session without widening mutation tools',async()=>{
  const t=new FleetDirectTransport([macPeer]);state.reply={structuredContent:{hostId:'MacBook-Pro-User.local',found:true}};
  await t.call('mcp:shell:MacBook-Pro-User.local:AgentHerder','agent_info',{sessionId:'native-exact',harness:'codex'});
  expect(state.spawns[0].body.params).toMatchObject({name:'agent_info',arguments:{sessionId:'native-exact',harness:'codex'}});
  await expect(t.call('mcp:shell:MacBook-Pro-User.local:AgentHerder','shell_exec',{})).rejects.toThrow('direct_tool_not_authorized');
  expect(state.spawns).toHaveLength(1);
 });
 it('uses a bounded twenty-second read deadline only for Mac native session reads and their identity/schema preflight',async()=>{
  const target='mcp:shell:MacBook-Pro-User.local:AgentHerder';const t=new FleetDirectTransport([macPeer]);
  await t.schema(target);
  await t.call(target,'fleet_node_info',{});
  await t.call(target,'agent_info',{sessionId:'native-exact',harness:'codex'});
  await t.readSession(target,'codex','native-exact');
  expect(state.spawns.map(s=>s.body.timeoutMs)).toEqual([20000,20000,20000,20000]);
  const other=new FleetDirectTransport([peer]);
  await other.call('mcp:shell:roomhacker-server-88:AgentHerder','agent_info',{sessionId:'native-exact',harness:'codex'});
  await other.readSession('mcp:shell:roomhacker-server-88:AgentHerder','codex','native-exact');
  expect(state.spawns.slice(4).map(s=>s.body.timeoutMs)).toEqual([10000,10000]);
 });
 it('does not reduce an explicitly configured longer Mac read deadline',async()=>{
  const t=new FleetDirectTransport([macPeer],35000);
  await t.readSession('mcp:shell:MacBook-Pro-User.local:AgentHerder','codex','native-exact');
  expect(state.spawns[0].body.timeoutMs).toBe(35000);
 });
 it('reports the bounded Python SIGALRM deadline with a stable diagnostic',async()=>{
  state.mode='exit';state.stderr='';state.exitSignal='SIGALRM';
  await expect(new FleetDirectTransport([macPeer]).call('mcp:shell:MacBook-Pro-User.local:AgentHerder','agent_info',{sessionId:'native-exact',harness:'codex'})).rejects.toThrow('direct_deadline');
  expect(state.spawns).toHaveLength(1);
 });
 it('mutation requires exact durable receiver intent and never forwards retryable raw create_session',async()=>{
  const t=new FleetDirectTransport([peer]);await expect(t.call('mcp:shell:roomhacker-server-88:AgentHerder','create_session',{})).rejects.toThrow('direct_create_identity');
  await t.call('mcp:shell:roomhacker-server-88:AgentHerder','create_session',{harness:'codex',name:'empty',cwd:'/home/roomhacker'},'a'.repeat(64));
  // The guard reads the recipient's own quota before the mutation.
  expect(state.spawns[0].body.params.name).toBe('model_quotas');
  const create=state.spawns.find(s=>s.body.params.name==='create_session');
  expect(create?.body.params.arguments).toMatchObject({variant:'fleet',inputId:'a'.repeat(64)});
  expect(state.spawns.some(s=>s.body.params.name==='fleet_create_session')).toBe(false);
 });
 it('closed/offline route does not fabricate a response or retry',async()=>{
  state.mode='exit';await expect(new FleetDirectTransport([peer]).schema('mcp:shell:roomhacker-server-88:AgentHerder')).rejects.toThrow('direct_peer_unavailable');expect(state.spawns).toHaveLength(1);
 });
 // Fast unit expected <1s/max3s: distinguish route, listener and identity failures without leaking peer output or retrying.
 it.each([
  ['ssh: connect to host 127.0.0.1 port 2222: Connection refused','direct_ssh_refused'],
  ['ssh: connect to host 127.0.0.1 port 2222: Operation timed out','direct_ssh_connect_timeout'],
  ['Host key verification failed.','direct_ssh_host_key_unverified'],
  ['urllib.error.URLError: <urlopen error [Errno 61] Connection refused>','direct_native_listener_unavailable'],
  ['TimeoutError: direct_deadline','direct_deadline'],
  ['RuntimeError: native_owner_identity_mismatch','native_owner_identity_mismatch'],
  ['private opaque provider details','direct_peer_unavailable'],
 ])('classifies %s without exposing stderr',async(stderr,reason)=>{
  state.mode='exit';state.stderr=stderr;
  await expect(new FleetDirectTransport([peer]).schema('mcp:shell:roomhacker-server-88:AgentHerder')).rejects.toThrow(new Error(reason));expect(state.spawns).toHaveLength(1);
 });
 it('oversized peer output is stopped and never returned',async()=>{
  state.mode='huge';await expect(new FleetDirectTransport([peer]).schema('mcp:shell:roomhacker-server-88:AgentHerder')).rejects.toThrow('direct_response_limit');expect(state.spawns[0].child.kill).toHaveBeenCalledOnce();
 });
 it('local owner gate excludes public aliases, remote clients, configured Hub bearer and foreign POST origin',()=>{
  const request=(headers:any={},method='GET',remoteAddress='127.0.0.1')=>({headers:{host:'localhost:4799',...headers},method,socket:{remoteAddress}} as IncomingMessage);
  expect(isDirectOwnerRequest(request())).toBe(true);expect(isDirectOwnerRequest(request({host:'agent44.bezrabotnyi.com'}))).toBe(false);expect(isDirectOwnerRequest(request({},'GET','192.168.2.75'))).toBe(false);expect(isDirectOwnerRequest(request({authorization:'Bearer existing'}))).toBe(false);expect(isDirectOwnerRequest(request({},'POST'))).toBe(false);expect(isDirectOwnerRequest(request({origin:'http://evil.local'},'POST'))).toBe(false);expect(isDirectOwnerRequest(request({origin:'http://localhost:4799'},'POST'))).toBe(true);
 });
 it('session reader has an owned remote deadline and cannot accept path/control injection',async()=>{
  const t=new FleetDirectTransport([peer]);expect(()=>t.readSession('mcp:shell:roomhacker-server-88:AgentHerder','codex','bad\nidentity')).toThrow('direct_session_invalid');
  await t.readSession('mcp:shell:roomhacker-server-88:AgentHerder','codex','native-id');const s=state.spawns[0];expect(s.body.method).toBe('session/read');expect(s.args.join(' ')).toContain('signal.setitimer');expect(s.args.join(' ')).toContain('NoRedirect');expect(s.body.params.sessionId).toBe('native-id');
 });
 it('at most three session reads hold slots until their actual requests settle',async()=>{
  let resolve!:()=>void;const pending=new Promise<void>(r=>{resolve=r;});const readSession=vi.fn(()=>pending);
  const readSessionDetails=vi.fn(async()=>({hostId:peer.hostId,details:{session:{id:'native-id',harness:'codex'},messages:[]}}));
  const service=new FleetCabinetService({hosts:[{hostId:peer.hostId,label:'88'}],scope:{profileId:'owner',userId:'roomhacker'},transportFactory:()=>({readSession,readSessionDetails,discover:async()=>({}),schema:async()=>({}),call:async()=>({})})});
  const a={hostId:peer.hostId,harness:'codex',nativeSessionId:'native-id'};
  const reads=[service.readSession(a),service.readSession(a),service.readSession(a)];
  await expect(service.readSession(a)).rejects.toThrow('fleet_session_read_unavailable');
  await expect(service.requestSession(a,{operation:'details'})).rejects.toThrow('fleet_session_read_unavailable');
  expect(readSessionDetails).not.toHaveBeenCalled();expect(readSession).toHaveBeenCalledTimes(3);
  resolve();await Promise.all(reads);await service.readSession(a);expect(readSession).toHaveBeenCalledTimes(4);
  expect((await service.requestSession(a,{operation:'details'})).status).toBe(200);
 });
 it('LAN public guard accepts only verified owner on its exact machine and forbids a foreign POST origin',async()=>{
  const req=(host:string,origin?:string)=>({method:origin?'POST':'GET',socket:{remoteAddress:'192.168.2.101'},headers:{host,cookie:'opaque',...(origin?{origin}:{})}} as IncomingMessage);
  const response=()=>({writeHead:vi.fn(),end:vi.fn()});const guard=createManagedFleetHttpGuard();
  const bad=response();expect(await guard(req('agent44.bezrabotnyi.com'),bad as any)).toBe(true);expect(bad.writeHead).toHaveBeenCalledWith(401,expect.anything());
  state.auth=true;expect(await guard(req('agent44.bezrabotnyi.com'),response() as any)).toBe(false);expect(await guard(req('agent88.bezrabotnyi.com'),response() as any)).toBe(true);
  const foreign=response();expect(await guard(req('agent44.bezrabotnyi.com','https://foreign.example'),foreign as any)).toBe(true);expect(foreign.writeHead).toHaveBeenCalledWith(403,expect.anything());
 });
 it('local native authority remains local and caller identity headers cannot authorize a LAN request',async()=>{
  const guard=createManagedFleetHttpGuard(),response={writeHead:vi.fn(),end:vi.fn()};
  const local={method:'POST',socket:{remoteAddress:'127.0.0.1'},headers:{host:'127.0.0.1:18791',authorization:'Bearer existing'}} as IncomingMessage;
  expect(await guard(local,response as any)).toBe(false);
  const fake={...local,socket:{remoteAddress:'192.168.2.75'},headers:{host:'127.0.0.1:18791','x-gptadmin-user':'roomhacker'}} as IncomingMessage;expect(await guard(fake,response as any)).toBe(true);expect(response.writeHead).toHaveBeenCalledWith(401,expect.anything());
 });
 it('managed public owner access does not read or copy another nodes native client credential',async()=>{
  state.auth=true;const handler=createConfiguredFleetApiHandler({clientConfigPath:'/missing/native/client/config.json'});const req={method:'GET',url:'/api/fleet/access',socket:{remoteAddress:'192.168.2.101'},headers:{host:'agent44.bezrabotnyi.com',cookie:'opaque'}} as IncomingMessage;const response={writeHead:vi.fn(),end:vi.fn()};
  expect(await handler(req,response as any)).toBe(true);expect(response.writeHead).toHaveBeenCalledWith(204,expect.anything());expect(state.spawns).toHaveLength(0);
 });
 it('preserves only the existing bearer-protected MCP and fleet routes, not arbitrary session access',async()=>{
  const response={writeHead:vi.fn(),end:vi.fn()};const guard=createManagedFleetHttpGuard('owned-secret');
  const req=(url:string,authorization:string)=>({url,method:'POST',socket:{remoteAddress:'192.168.2.75'},headers:{host:'agent44.bezrabotnyi.com',authorization}} as IncomingMessage);
  expect(await guard(req('/mcp','Bearer owned-secret'),response as any)).toBe(false);
  // The MCP resource server rejects this bearer with its OAuth challenge;
  // the public fleet guard leaves that exact route to its downstream check.
  expect(await guard(req('/mcp','Bearer wrong'),response as any)).toBe(false);
  expect(await guard(req('/api/sessions','Bearer owned-secret'),response as any)).toBe(true);
  expect(await guard(req('/api/fleet/hosts','Bearer downstream-verified'),response as any)).toBe(false);
 });
 it('public owner binding refuses a different configured owner before constructing a fleet scope',async()=>{
  state.auth=true;const handler=createConfiguredFleetApiHandler({userId:'foreign'});const request={method:'GET',url:'/api/fleet/access',socket:{remoteAddress:'192.168.2.101'},headers:{host:'agent44.bezrabotnyi.com',cookie:'opaque'}} as IncomingMessage;const response={writeHead:vi.fn(),end:vi.fn()};
  expect(await handler(request,response as any)).toBe(true);expect(response.writeHead).toHaveBeenCalledWith(403,expect.anything());expect(state.spawns).toHaveLength(0);
 });
 it('public access probe never accepts a mutation',async()=>{
  state.auth=true;const handler=createConfiguredFleetApiHandler();const request={method:'POST',url:'/api/fleet/access',socket:{remoteAddress:'192.168.2.101'},headers:{host:'agent44.bezrabotnyi.com',cookie:'opaque',origin:'https://agent44.bezrabotnyi.com'}} as IncomingMessage;const response={writeHead:vi.fn(),end:vi.fn()};
  expect(await handler(request,response as any)).toBe(true);expect(response.writeHead).toHaveBeenCalledWith(405,expect.anything());expect(state.spawns).toHaveLength(0);
 });
 it('actual Python frame logic tolerates a UTF8 character split between HTTP chunks (fake network, local logic only)',async()=>{
  const {execFileSync}=await vi.importActual<typeof import('node:child_process')>('node:child_process');
  const program=readFileSync('src/mesh/fleet-direct-transport.ts','utf8').split('const bridge=String.raw`')[1]!.split('`;')[0]!;
  const fixture=String.raw`import sys,json,io,socket,pwd,os,urllib.request
source=json.loads(sys.stdin.read())['program']
os.environ['AGENT_HERDER_HTTP_TOKEN']='isolated-fixture-token'
class Response:
 def __init__(self,request):
  r=json.loads(request.data);self.headers={'Content-Type':'text/event-stream'}
  data=('event: message\ndata: '+json.dumps({'jsonrpc':'2.0','id':r.get('id'),'result':{'marker':'Я'*3000}},ensure_ascii=False)+'\n\n').encode()
  split=data.index('Я'.encode())+1;self.chunks=[data[:split],data[split:]]
 def __enter__(self):return self
 def __exit__(self,*args):return False
 def read1(self,n):return self.chunks.pop(0) if self.chunks else b''
class Opener:
 def open(self,request,timeout):return Response(request)
urllib.request.build_opener=lambda *args:Opener()
request={'hostId':socket.gethostname(),'nativeUser':pwd.getpwuid(os.getuid()).pw_name,'port':18791,'timeoutMs':10000,'method':'tools/call','params':{'name':'mesh_snapshot','arguments':{'limit':3}}}
sys.stdin=io.TextIOWrapper(io.BytesIO(json.dumps(request).encode()))
exec(compile(source,'owned-http-bridge','exec'))`;
  // Allow interpreter startup before the bridge starts its own 10s deadline.
  const stdout=execFileSync('/usr/bin/python3',['-I','-S','-B','-c',fixture],{input:JSON.stringify({program}),encoding:'utf8',timeout:15000,maxBuffer:65536});expect(JSON.parse(stdout).marker).toBe('Я'.repeat(3000));
 },20000);
 it.each(['history-unavailable','history-response','history-tail','foreign-id','foreign-host','auth-failure'])('actual bridge local logic preserves native metadata/history distinction: %s',async(mode)=>{
  const {execFileSync}=await vi.importActual<typeof import('node:child_process')>('node:child_process');
  const program=readFileSync('src/mesh/fleet-direct-transport.ts','utf8').split('const bridge=String.raw`')[1]!.split('`;')[0]!;
  const fixture=String.raw`import sys,json,io,socket,pwd,os,urllib.request,urllib.error
packet=json.loads(sys.stdin.read());source=packet['program'];mode=packet['mode']
os.environ['AGENT_HERDER_HTTP_TOKEN']='isolated-fixture-token'
class Response:
 def __init__(self,value):self.headers={'Content-Type':'application/json'};self.body=io.BytesIO(json.dumps(value).encode())
 def __enter__(self):return self
 def __exit__(self,*args):return False
 def read1(self,n):return self.body.read(n)
 def read(self,n):return self.body.read(n)
class Opener:
 def open(self,request,timeout):
  if isinstance(request,str):
   if '/details?' in request:
    if mode=='history-tail':
     count=int(urllib.parse.parse_qs(urllib.parse.urlsplit(request).query).get('limit',['0'])[0]); messages=[{'role':'user','text':'real request'}]+[{'role':'assistant','text':'reply'}]*9
     return Response({'session':{'id':'native-id','harness':'codex'},'history':{'source':'acp-load','complete':False},'messages':messages[-count:]})
    if mode=='history-response':return Response({'session':{'id':'native-id','harness':'codex'},'history':{'source':'unavailable','complete':False},'messages':[]})
    if mode=='foreign-host':return Response({'session':{'id':'native-id','harness':'codex','hostId':'another-owner'},'messages':[{'text':'OTHER_HISTORY'}]})
    raise urllib.error.HTTPError(request,401 if mode=='auth-failure' else 502,'unavailable',{},io.BytesIO())
   return Response({'session':{'id':'foreign' if mode=='foreign-id' else 'native-id','harness':'codex','title':'verified'}})
  r=json.loads(request.data);result={'content':[{'text':json.dumps({'hostId':socket.gethostname(),'nativeUser':pwd.getpwuid(os.getuid()).pw_name})}]} if r['method']=='tools/call' else {}
  return Response({'jsonrpc':'2.0','id':r.get('id'),'result':result})
urllib.request.build_opener=lambda *args:Opener()
request={'hostId':socket.gethostname(),'nativeUser':pwd.getpwuid(os.getuid()).pw_name,'port':18791,'timeoutMs':10000,'method':'session/read','params':{'harness':'codex','sessionId':'native-id'}}
sys.stdin=io.TextIOWrapper(io.BytesIO(json.dumps(request).encode()))
exec(compile(source,'owned-http-bridge','exec'))`;
  const execute=()=>execFileSync('/usr/bin/python3',['-I','-S','-B','-c',fixture],{input:JSON.stringify({program,mode}),encoding:'utf8',timeout:5000,maxBuffer:65536,stdio:['pipe','pipe','pipe']});
  if(mode==='history-tail'){const actual=JSON.parse(execute());expect(actual.details.messages.some((m:any)=>m.role==='user'&&m.text==='real request')).toBe(true);expect(actual.details.history.complete).toBe(false);}
  else if(mode==='history-response'){expect(JSON.parse(execute()).details.historyUnavailable).toBe(true);}
  else if(mode==='history-unavailable'){const actual=JSON.parse(execute());expect(actual.details.session.id).toBe('native-id');expect(actual.details.historyUnavailable).toBe(true);expect(actual.details.messages).toBeUndefined();}
  else expect(execute).toThrow(mode==='auth-failure'?'HTTP Error 401':'native_session_identity_mismatch');
 });
 it('receiver once-record survives client/server factory replacement and preserves unknown without another native create',async()=>{
  let callback:any;const server={registerTool:(name:string,_spec:any,fn:any)=>{if(name==='fleet_create_session')callback=fn;}};const create=vi.fn(async({cwd}:{cwd:string})=>({id:'native-id',cwd}));const deps={adapters:new Map([['codex',{createSession:create}]])} as any;
  registerFleetNodeTools(server as any,deps);const args={inputId:'a'.repeat(64),harness:'codex',name:'empty',cwd:state.home};const first=await callback(args);expect(first.structuredContent).toMatchObject({ok:true,created:true,alreadyExisted:false,sessionId:'native-id'});const firstText=JSON.parse(first.content[0].text);expect(firstText).toMatchObject({alreadyExisted:false,sessionId:'native-id'});registerFleetNodeTools(server as any,deps);const repeat=await callback(args);expect(repeat.structuredContent).toMatchObject({ok:true,created:true,alreadyExisted:true,sessionId:'native-id'});expect(JSON.parse(repeat.content[0].text)).toMatchObject({alreadyExisted:true,sessionId:'native-id'});expect(create).toHaveBeenCalledOnce();
  create.mockRejectedValueOnce(new Error('native socket closed'));const lost={...args,inputId:'b'.repeat(64)};const unknown=await callback(lost);registerFleetNodeTools(server as any,deps);expect(await callback(lost)).toEqual(unknown);expect(create).toHaveBeenCalledTimes(2);expect(JSON.parse(unknown.content[0].text).state).toBe('unknown');
 });
 it('registered Fleet node forwards the exact project selector only to the scoped Codex runtime',async()=>{
  let callback:any;let schema:any;const create=vi.fn(async(input:any)=>({state:'created',inputId:input.inputId,address:{hostId:state.host,harness:'codex',nativeSessionId:'scoped-native'},launchCwd:'/configured/root',retryable:false}));
  const runtime={create,validateReadiness:vi.fn(async()=>true)};const ownerJournal={once:vi.fn(async(_request:any,operation:()=>Promise<any>)=>operation())};
  const server={registerTool:(name:string,spec:any,fn:any)=>{if(name==='fleet_create_session'){schema=spec;callback=fn;}}};
  registerFleetNodeTools(server as any,{adapters:new Map(),integratorRuntime:runtime as any,ownerJournal:ownerJournal as any});
  expect(schema.inputSchema.shape.project).toBeDefined();
  const projectReadiness={state:'ready',projectId:'project-alpha',projectRoot:'/configured/root',rootIdentity:'root-identity',policyRevision:'policy-v1',hostId:state.host,harness:'codex',harnessVersion:'codex-test',model:'gpt-6-luna',requiredTools:[],availableTools:[],availableModels:['gpt-6-luna'],resourceReady:true,runtimeInstanceId:'runtime-1',cwd:'/caller/cwd',pathResolution:{requestedCwd:'/caller/cwd',canonicalCwd:'/caller/cwd',rootPath:'/configured/root',contained:true,identityMatches:true},observedAtMs:Date.now()};
  const input={inputId:'e'.repeat(64),harness:'codex',name:'scoped task',cwd:'/caller/cwd',project:'project-alpha',projectReadinessContract:'integrator-host-readiness-v1',projectReadiness};
  const result=await callback(input);expect(ownerJournal.once).toHaveBeenCalledWith({...input,hostId:state.host},expect.any(Function));
  expect(runtime.validateReadiness).toHaveBeenCalledOnce();
  expect(create).toHaveBeenCalledWith({inputId:input.inputId,name:input.name,cwd:input.cwd,project:input.project,harness:input.harness,projectReadinessContract:input.projectReadinessContract,projectReadiness:input.projectReadiness});
  expect(JSON.parse(result.content[0].text)).toMatchObject({ok:true,sessionId:'scoped-native',cwd:'/configured/root'});
 });
});

describe('Fleet Direct SSH attachment frames', () => {
 const receiver = {hostId:'attachment-peer', sshHost:'fixture.invalid', nativeUser:'fixture-owner', port:1, python:'/usr/bin/python3'};
 const target = 'mcp:shell:attachment-peer:AgentHerder';
 const transport = () => new FleetDirectTransport([receiver], 10000, null);
 const attachment = (bytes:Buffer, index=0) => ({
  name:`вложение-"${index}".bin`, mime_type:'application/octet-stream', data_base64:bytes.toString('base64'),
 });
 const delivery = (harness:string, files:ReturnType<typeof attachment>[]) => ({
  target:{hostId:receiver.hostId, harness, nativeSessionId:'recipient'},
  sender:{hostId:state.host, harness:'codex', nativeSessionId:'sender'},
  inputId:'attachment-input', message:harness==='chatgpt'?'':'Тестовое сообщение', attachments:files,
 });

 // Run the exact Python command selected by the SSH transport. Its only HTTP
 // peer is an in-memory opener which acknowledges the received file hashes.
 async function runBridge(command:string, body:string) {
  const {spawnSync} = await vi.importActual<typeof import('node:child_process')>('node:child_process');
  const fixture = String.raw`import base64,hashlib,io,json,pwd,shlex,socket,sys,types,urllib.request
command=shlex.split(sys.argv[1]);source=command[command.index('-c')+1];sys.argv=['-c']+command[command.index('-c')+2:]
socket.gethostname=lambda:'attachment-peer'
pwd.getpwuid=lambda uid:types.SimpleNamespace(pw_name='fixture-owner',pw_dir='/nonexistent')
stream=sys.stdin.buffer
class Frame:
 def read(self,n):
  assert 0<n<=3*1024*1024+1
  return stream.read(n)
sys.stdin=types.SimpleNamespace(buffer=Frame())
class Response:
 def __init__(self,data):self.body=io.BytesIO(json.dumps(data).encode());self.headers={'Content-Type':'application/json'}
 def __enter__(self):return self
 def __exit__(self,*args):return False
 def read1(self,n):return self.body.read(n)
class Opener:
 def open(self,request,timeout):
  print('fixture-http',file=sys.stderr)
  assert request.full_url=='http://127.0.0.1:1/mcp' and request.get_header('Authorization')=='Bearer fixture-only'
  rpc=json.loads(request.data);params=rpc['params'];result={}
  if rpc['method']=='tools/call':
   args=params['arguments']
   result={'tool':params['name'],'message':args.get('message'),'files':[
    [f['name'],f['mime_type'],hashlib.sha256(base64.b64decode(f['data_base64'],validate=True)).hexdigest()] for f in args.get('attachments',[])]}
  return Response({'id':rpc.get('id'),'result':result})
urllib.request.build_opener=lambda *args:Opener()
exec(compile(source,'fleet-direct-bridge','exec'))`;
  return spawnSync('/usr/bin/python3', ['-I','-S','-B','-c',fixture,command], {
   input:body, encoding:'utf8', timeout:5000, maxBuffer:65536, env:{AGENT_HERDER_HTTP_TOKEN:'fixture-only'},
  });
 }

 it.each(['chatgpt','zai'])('carries 16 files totalling exactly 2 MiB through stdin to %s', async harness => {
  const originals = Array.from({length:16}, (_,i) => Buffer.alloc(128*1024, i+1));
  const args = delivery(harness, originals.map((bytes,i)=>attachment(bytes,i)));
  await transport().call(target, 'deliver', args);
  expect(state.spawns).toHaveLength(1);
  const call = state.spawns[0];
  expect(call.bin).toBe('/usr/bin/ssh');
  expect(call.args).toEqual(expect.arrayContaining(['BatchMode=yes','StrictHostKeyChecking=yes',receiver.sshHost]));
  const argv = call.args.join(' ');
  for (const file of args.attachments) {
   expect(argv).not.toContain(file.name);
   expect(argv).not.toContain(file.data_base64.slice(0,48));
  }
  const result = await runBridge(call.args.at(-1), JSON.stringify(call.body));
  expect(result.status, result.stderr).toBe(0);
  expect(JSON.parse(result.stdout)).toEqual({tool:'deliver', message:args.message, files:originals.map((bytes,i)=>[
   args.attachments[i]!.name, args.attachments[i]!.mime_type, createHash('sha256').update(bytes).digest('hex'),
  ])});
 });

 it('checks the extended frame ceiling, addressed tool and native owner before HTTP', async () => {
  const args = delivery('chatgpt',[attachment(Buffer.alloc(16384))]);
  await transport().call(target,'deliver',args);
  const {body,args:argv} = state.spawns[0];
  for (const [input,reason] of [
   [' '.repeat(3*1024*1024+1),'direct_request_limit'],
   [JSON.stringify({...body,params:{name:'mesh_deliver',arguments:args}}),'direct_request_limit'],
   [JSON.stringify({...body,params:{name:'deliver',arguments:{...args,target:{...args.target,hostId:'foreign'}}}}),'direct_request_limit'],
   [JSON.stringify({...body,nativeUser:'foreign'}),'native_owner_identity_mismatch'],
  ] as const) {
   const result = await runBridge(argv.at(-1),input);
   expect(result.status).not.toBe(0);
   expect(result.stderr).toContain(reason);
   expect(result.stderr).not.toContain('fixture-http');
  }
 });

 it('refuses invalid attachment deliveries before spawning a peer', async () => {
  const t = transport();
  const args = delivery('zai', [attachment(Buffer.from([1]))]);
  for (const invalid of [
   {...args, attachments:[{...args.attachments[0], data_base64:'AB=='}]},
   {...args, attachments:Array(17).fill(attachment(Buffer.alloc(0)))},
   {...args, attachments:[attachment(Buffer.alloc(2*1024*1024)), attachment(Buffer.alloc(1))]},
   {...args, target:{...args.target, harness:'codex'}},
   {...args, target:{...args.target, hostId:'another-peer'}},
   {...args, message:''},
   {...args, extra:'x'.repeat(17000)},
  ]) {
   expect(await t.call(target,'deliver',invalid)).toMatchObject({state:'not_attempted',inputId:args.inputId,retryable:false});
  }
  await expect(t.call(target,'deliver',{...args,sender:{...args.sender,hostId:'foreign'}})).rejects.toThrow('direct_sender_host_mismatch');
  await expect(t.call('mcp:shell:foreign:AgentHerder','deliver',args)).rejects.toThrow('direct_target_not_authorized');
  await expect(t.call(target,'shell_exec',args)).rejects.toThrow('direct_tool_not_authorized');
  expect(state.spawns).toHaveLength(0);
 });

 it('allows legacy ordinary delivery without sender attribution', async () => {
  const t = transport();
  const args = {hostId:peer.hostId,sessionId:'native-session',harness:'codex',inputId:'input-once',message:'fixture',activation:'always',serviceTier:'fast'};
  await t.call(target,'deliver',args);
  expect(state.spawns.some(call => call.body.params?.name === 'deliver')).toBe(true);
  await expect(t.call(target,'deliver',{...args,sender:{hostId:'forged'}})).rejects.toThrow('direct_sender_host_mismatch');
 });

 it('keeps the 16 KiB limit for ordinary and compatibility calls on both ends', async () => {
  const t = transport();
  const args = {label:''};
  const frame = { ...receiver, method:'tools/call', params:{name:'workspace_probe',arguments:args}, timeoutMs:10000 };
  args.label = 'x'.repeat(16384 - Buffer.byteLength(JSON.stringify(frame)));
  await t.call(target,'workspace_probe',args);
  const command = state.spawns[0].args.at(-1);
  expect((await runBridge(command,JSON.stringify(frame))).status).toBe(0);
  args.label += 'x';
  await expect(t.call(target,'workspace_probe',args)).rejects.toThrow('direct_request_limit');
  const rejected = await runBridge(command,JSON.stringify(frame));
  expect(rejected.status).not.toBe(0);
  expect(rejected.stderr).not.toContain('fixture-http');
  const files = delivery('zai',[attachment(Buffer.alloc(16384))]);
  for (const tool of ['mesh_deliver','send_message']) {
   await expect(t.call(target,tool,files)).rejects.toThrow('direct_request_limit');
  }
  const escapedCaption = 'x'+'\u0001'.repeat(3999);
  await expect(t.call(target,'deliver',{...files,message:escapedCaption,attachments:[]})).rejects.toThrow('direct_request_limit');
  expect(state.spawns).toHaveLength(1);
 });

 it('does not replay a rejected call on SSH when the regular mesh was selected', async () => {
  const args = delivery('zai',[attachment(Buffer.alloc(65536))]);
  const mesh = {discover:vi.fn(),schema:vi.fn(),call:vi.fn().mockRejectedValue(new Error('fixture exec limit'))};
  const t = new FleetDirectTransport([receiver],10000,mesh);
  await expect(t.call(target,'deliver',args)).rejects.toThrow('fixture exec limit');
  expect(mesh.call).toHaveBeenCalledOnce();
  expect(state.spawns).toHaveLength(0);
 });
});
