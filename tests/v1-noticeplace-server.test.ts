import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { createServer, type Server } from 'node:http';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AutomationLaunchPolicyStore } from '../src/automation-launch-policy.js';
import { attemptInputId, dispatchProjectLaunch, ProjectLaunchAttemptLog } from '../src/automation/project-launch-dispatch.js';
import { createNoticePlaceIncidentRouter, createNoticePlaceRustRunner, type NoticePlaceRustToolPort } from '../src/automation/v1-noticeplace-rust.js';
import { resumeNoticePlaceSession } from '../src/automation/v1-noticeplace-resume.js';
import { NOTICEPLACE_V1_MODEL } from '../src/automation/v1-noticeplace-launch.js';
import { createV1NoticePlaceServer } from '../src/v1-noticeplace-server.js';
import { noticePlaceOwnerNodeStatus, validateNoticePlaceOwnerState } from '../src/automation/v1-noticeplace-owner-state.js';
import { classifyNoticePlaceExecution, createNoticePlaceRustAutopilotPort } from '../src/automation/v1-noticeplace-runtime.js';

const token = 'test-only-noticeplace-token';
const coreRef='session:66ecba3bf525a89f494b9f2c7ebc8421';
const nativeId='ses_e434b3fc0ffeNkQ5AJ1nuWLYgl';
/** Exact shape of the direct Agent Herder MCP's inline session_create answer (tests/v1-noticeplace-rust.test.ts) as the real MCP port hands it to the runner. */
const directInlineCreate={create:{effect:'confirmed',session_ref:coreRef},prompt:{native_receipt_id:'native-receipt-direct',outcome:'confirmed'},callback:{state:'unsupported',reason:'no_parent'}};
let root: string;
let servers: Server[];
let wireCalls: Array<{tool:string,args:Record<string,unknown>;key?:string}>;
let wireMode: 'normal'|'direct-inline'|'delayed-complete'|'unknown-create'|'partial-create'|'nested-create-prompt-unknown'|'iserror-create-unknown'|'human-stop'|'completed-without-admission' = 'normal';
let taskReads = 0;
let ownerMode: 'confirmed'|'unknown'|'stopped' = 'confirmed';
let sessionReadCalls:Array<{sessionRef:string;kind:'progress'|'details'}>;
let resumeMode:'confirmed'|'human-stop'|'unknown'|'task-only'|'immediate-human-stop'|'immediate-unsupported'|'working-then-completed'='confirmed';
let autopilotCalls:string[];
let resumeTaskReads=0;
let identityMode:'confirmed'|'null'|'throws'='confirmed';
let deliveryMode:'start'|'queue'='queue';
let executionRead: undefined|{read(input:{sessionRef:string;nativeSessionId:string;nativeInputMessageId:string;created:boolean}):Promise<Record<string,unknown>>};

beforeEach(async () => { root = await mkdtemp(join(process.cwd(),'.tmp/noticeplace-v1-')); servers=[]; wireCalls=[]; wireMode='normal'; taskReads=0; ownerMode='confirmed'; sessionReadCalls=[]; resumeMode='confirmed'; autopilotCalls=[]; resumeTaskReads=0; identityMode='confirmed'; deliveryMode='queue'; executionRead=undefined; vi.stubEnv('NOTICEPLACE_HEALTH_LAUNCH_TOKEN',token); });
afterEach(async () => { await Promise.all(servers.map(s=>new Promise<void>(resolve=>s.close(()=>resolve())))); vi.unstubAllEnvs(); await rm(root,{recursive:true,force:true}); });

const policy = {
  version:1 as const, allowedHarnesses:['opencode' as const], preferredHarness:'opencode' as const,
  models:{opencode:NOTICEPLACE_V1_MODEL},
  projectRoutes:{'/workspace/infra':{harnesses:['opencode' as const],models:{opencode:NOTICEPLACE_V1_MODEL},aliases:['infra-service']}},
};
const facts = {id:'incident-opaque-42',project:'infra-service',source_id:'monitor-a',consumer_id:'consumer-a',host_id:'server-100',problem_type:'service'};
const input = {purpose:'noticeplace.health-analysis',project:'infra-service',cwd:'/workspace/infra',message:`Repair from trusted telemetry\n${JSON.stringify(facts)}`,operation_id:'op-stable-42',harness:'opencode',model:NOTICEPLACE_V1_MODEL,mode:'queue'};

function fakeRust(): NoticePlaceRustToolPort & { calls: Array<{tool:string,args:Record<string,unknown>;key?:string}> } {
  const state = { calls: [] as Array<{tool:string,args:Record<string,unknown>;key?:string}> };
  return { ...state, async call(tool,args,key) {
    state.calls.push({tool,args,key}); wireCalls.push({tool,args,key});
    if (tool==='session_create') return wireMode==='direct-inline' ? directInlineCreate : {structuredContent:{task_ref:'task-create-1',status:'working',native_task:true}};
    if (tool==='compat_task') {
      taskReads++;
      if (wireMode==='delayed-complete' && taskReads===1) return {structuredContent:{resultType:'complete',taskId:'task-create-1',status:'working'}};
      if (args.task_ref==='delivery-task-2') return {structuredContent:{resultType:'complete',taskId:'delivery-task-2',status:'completed',result:{isError:wireMode==='human-stop',structuredContent:wireMode==='human-stop'?{code:'human_stop',effect:'none'}:{outcome:'confirmed',native_receipt_id:'native-receipt-2'}}}};
      if (wireMode==='unknown-create') return {structuredContent:{resultType:'complete',taskId:'task-create-1',status:'completed',result:{isError:true,structuredContent:{create:{effect:'unknown'},prompt:{effect:'unknown',code:'outcome_unknown'}}}}};
      if (wireMode==='partial-create'||wireMode==='iserror-create-unknown') return {structuredContent:{resultType:'complete',taskId:'task-create-1',status:'completed',result:{isError:true,structuredContent:{create:{effect:'confirmed',session_ref:coreRef},prompt:{effect:'unknown',code:'outcome_unknown'}}}}};
      if (wireMode==='nested-create-prompt-unknown') return {structuredContent:{resultType:'complete',taskId:'task-create-1',status:'completed',result:{isError:false,structuredContent:{create:{effect:'confirmed',session_ref:coreRef,metadata:{state:'confirmed'}},prompt:{effect:'unknown',code:'outcome_unknown',metadata:{admitted:true,state:'confirmed'}}}}}};
      if (wireMode==='human-stop') return {structuredContent:{resultType:'complete',taskId:'task-create-1',status:'completed',result:{isError:true,structuredContent:{create:{effect:'confirmed',session_ref:coreRef},prompt:{code:'human_stop',effect:'none'}}}}};
      if (wireMode==='completed-without-admission') return {structuredContent:{resultType:'complete',taskId:'task-create-1',status:'completed',result:{isError:false,structuredContent:{create:{effect:'confirmed',session_ref:coreRef},prompt:{}}}}};
      return {structuredContent:{resultType:'complete',taskId:'task-create-1',status:'completed',result:{isError:false,structuredContent:{create:{effect:'confirmed',session_ref:coreRef},prompt:{outcome:'confirmed',native_receipt_id:'native-receipt-1'}}}}};
    }
    if (tool==='session_list') return {structuredContent:{sessions:[{session_ref:coreRef,native:{session_id:nativeId,status:'stopped',title:'repair'}}],complete:true,next_cursor:null}};
    if (tool==='deliver_message') return {structuredContent:{task_ref:'delivery-task-2',status:'working',native_task:true}};
    throw new Error(`unexpected tool ${tool}`);
  }};
}

async function listen(nativeSessionRead?: {read(input:unknown):Promise<{status:number;body:Record<string,unknown>}>}): Promise<{server:Server;url:string}> {
  const rust=fakeRust();
  const policyStore=new AutomationLaunchPolicyStore(join(root,'policy.json'));
  await policyStore.replace(policy);
  const attempts=new ProjectLaunchAttemptLog(join(root,'attempts.json'));
  const instance={instanceRef:'opencode-instance-test',harness:'opencode' as const,model:NOTICEPLACE_V1_MODEL,cwd:'/workspace/infra',deliveryMode};
  const runner=createNoticePlaceRustRunner({port:rust,instance,incidentRouter:createNoticePlaceIncidentRouter(join(root,'incident-bindings.json'),rust,instance)});
  const ownerState={async read():Promise<unknown>{
    if(ownerMode==='unknown') return {ok:false};
    return {ok:true,state:{disarmed:ownerMode==='confirmed'?false:true,records:[{scope:'*',forbidden:ownerMode==='stopped'}]},nodes:['server-100','server-44','server-88'].map(hostId=>({hostId,status:'confirmed'}))};
  }};
  const autopilot={async get({sessionId}:{sessionId:string}){autopilotCalls.push(`get:${sessionId}`);return {enabled:false,sessionId};},async arm({sessionId,enabled}:{sessionId:string;enabled:boolean}){autopilotCalls.push(`arm:${sessionId}`);return {enabled,sessionId};}};
  const server=createV1NoticePlaceServer({policyStore,attempts,runner,ownerState,autopilot,...(executionRead?{executionRead}:{}),
    identity:{async toCoreRef(id){return id===nativeId||id===coreRef?coreRef:null;},async toNativeId(ref){if(identityMode==='throws')throw new Error('identity lookup unavailable');return identityMode==='null'?null:ref===coreRef?nativeId:null;}},
    resume:{deliveryMode,async call(tool,args,key){wireCalls.push({tool,args,key});
      if(tool==='deliver_message'&&resumeMode==='immediate-human-stop')return {isError:true,structuredContent:{code:'human_stop_active',effect:'none'}};
      if(tool==='deliver_message'&&resumeMode==='immediate-unsupported')return {isError:true,structuredContent:{code:'unsupported_mode',effect:'none'}};
      if(tool==='deliver_message')return {structuredContent:{task_ref:'resume-task-1'}};
      if(tool==='compat_task'){
        resumeTaskReads++;
        if(resumeMode==='working-then-completed'&&resumeTaskReads===1)return {structuredContent:{resultType:'complete',taskId:'resume-task-1',status:'working'}};
        if(resumeMode==='task-only')return {structuredContent:{resultType:'complete',taskId:'resume-task-1',status:'completed',result:{isError:false,structuredContent:{}}}};
        if(resumeMode==='unknown')return {structuredContent:{resultType:'complete',taskId:'resume-task-1',status:'unknown'}};
        if(resumeMode==='human-stop')return {structuredContent:{resultType:'complete',taskId:'resume-task-1',status:'completed',result:{isError:true,structuredContent:{code:'human_stop',effect:'none'}}}};
        return {structuredContent:{resultType:'complete',taskId:'resume-task-1',status:'completed',result:{isError:false,structuredContent:{outcome:'confirmed',native_receipt_id:'resume-receipt-1'}}}};
      }
      throw new Error(`unexpected resume tool ${tool}`);
    }},
    sessionRead:{async read(sessionRef,kind){sessionReadCalls.push({sessionRef,kind});return kind==='progress'?{session:{id:sessionRef},progress:{items:['legacy-progress-shape']}}:{session:{id:sessionRef},details:{messages:['legacy-details-shape']}};}},
    ...(nativeSessionRead?{nativeSessionRead:nativeSessionRead as never}:{})});
  servers.push(server);
  await new Promise<void>(resolve=>server.listen(0,'127.0.0.1',resolve));
  const address=server.address(); if(!address||typeof address==='string')throw new Error('missing local test address');
  return {server,url:`http://127.0.0.1:${address.port}`};
}

describe('V1 NoticePlace HTTP → Rust MCP consumer',()=>{
  it('durably preserves the native input receipts for create and resumed delivery',async()=>{
    const {url}=await listen();
    const post=(operation_id:string)=>fetch(`${url}/api/automation/project-launch`,{method:'POST',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},body:JSON.stringify({...input,operation_id})});
    await post('receipt-create');
    await post('receipt-resume');
    const log=new ProjectLaunchAttemptLog(join(root,'attempts.json'));
    expect(await log.attempts('/workspace/infra','receipt-create',true)).toEqual(expect.arrayContaining([expect.objectContaining({result:expect.objectContaining({nativeInputMessageId:'native-receipt-1'})})]));
    expect(await log.attempts('/workspace/infra','receipt-resume',true)).toEqual(expect.arrayContaining([expect.objectContaining({result:expect.objectContaining({nativeInputMessageId:'native-receipt-2'})})]));
  });
  it('can disarm only the addressed test session after repair',async()=>{
    const {url}=await listen();
    const response=await fetch(`${url}/api/autopilot/sessions/opencode/${nativeId}`,{method:'PUT',headers:{'content-type':'application/json'},body:JSON.stringify({enabled:false,cwd:'/workspace/infra'})});
    expect(response.status).toBe(200);
    expect(await response.json()).toMatchObject({enabled:false,sessionId:nativeId,core_session_ref:coreRef});
    expect(autopilotCalls).toEqual([`arm:${coreRef}`]);
    const read=await fetch(`${url}/api/autopilot/sessions/opencode/${coreRef}?cwd=%2Fworkspace%2Finfra`);
    expect(read.status).toBe(200);
    expect(await read.json()).toMatchObject({sessionId:nativeId,core_session_ref:coreRef,enabled:false});
    expect(autopilotCalls).toEqual([`arm:${coreRef}`,`get:${coreRef}`]);
    expect(wireCalls).toHaveLength(0);
  });
  it('serves the installed OpenCode progress/details paths through the injected legacy-shape reader',async()=>{
    const {url}=await listen();
    const progress=await fetch(`${url}/api/sessions/opencode/${nativeId}/progress?limit=5&history=auto`);
    const details=await fetch(`${url}/api/sessions/opencode/${coreRef}/details?limit=1&history=auto`);
    expect(progress.status).toBe(200);
    expect(await progress.json()).toEqual({session:{id:nativeId},progress:{items:['legacy-progress-shape']}});
    expect(details.status).toBe(200);
    expect(await details.json()).toEqual({session:{id:nativeId},details:{messages:['legacy-details-shape']}});
    expect(sessionReadCalls).toEqual([{sessionRef:coreRef,kind:'progress'},{sessionRef:coreRef,kind:'details'}]);
    expect(wireCalls).toHaveLength(0);
  });

  it.each(['queue','start'] as const)('resumes the exact session with configured %s mode and a native receipt',async(mode)=>{
    deliveryMode=mode;
    const {url}=await listen();
    const response=await fetch(`${url}/api/sessions/opencode/${nativeId}/resume`,{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({message:'continue the existing repair\nwith this follow-up',humanRequested:false,inputId:'resume-input-7'})});
    expect(response.status).toBe(200);
    const body=await response.json();
    expect(body).toMatchObject({ok:true,admitted:true,outcome:'accepted',sessionId:nativeId,core_session_ref:coreRef,inputId:'resume-input-7',native_receipt_id:'resume-receipt-1'});
    expect(body).toMatchObject({native_receipt:{outcome:'confirmed',native_receipt_id:'resume-receipt-1'}});
    expect(wireCalls.filter(call=>call.tool==='deliver_message')).toEqual([{tool:'deliver_message',args:{session_ref:coreRef,message:'continue the existing repair\nwith this follow-up',mode:deliveryMode,request_key:'resume-input-7'},key:'resume-input-7'}]);
  });

  it('does not invent a resume mode when its configured port is missing one',async()=>{
    const call=vi.fn(async()=>({structuredContent:{task_ref:'must-not-submit'}}));
    const result=await resumeNoticePlaceSession({coreSessionRef:coreRef,message:'continue',humanRequested:false,inputId:'resume-no-mode',port:{call} as never});
    expect(result).toMatchObject({outcome:'not_sent',effect:'none',code:'unsupported_mode'});
    expect(call).not.toHaveBeenCalled();
  });

  it('polls the same working task to completion without resending deliver',async()=>{
    resumeMode='working-then-completed';
    const {url}=await listen();
    const response=await fetch(`${url}/api/sessions/opencode/${nativeId}/resume`,{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({message:'continue',humanRequested:false,inputId:'resume-working'})});
    expect(response.status).toBe(200);
    expect(await response.json()).toMatchObject({ok:true,admitted:true,outcome:'accepted',sessionId:nativeId,inputId:'resume-working',native_receipt_id:'resume-receipt-1'});
    expect(wireCalls.filter(call=>call.tool==='deliver_message')).toHaveLength(1);
    expect(wireCalls.filter(call=>call.tool==='compat_task')).toHaveLength(2);
  });

  it('returns bounded UNKNOWN quickly when a task remains working',async()=>{
    const calls:string[]=[];
    const result=await resumeNoticePlaceSession({coreSessionRef:coreRef,message:'continue',humanRequested:false,inputId:'resume-timeout',pollIntervalMs:0,pollDeadlineMs:0,
      port:{deliveryMode:'queue',async call(tool){calls.push(tool);return tool==='deliver_message'
        ?{structuredContent:{task_ref:'resume-task-timeout'}}
        :{structuredContent:{resultType:'complete',taskId:'resume-task-timeout',status:'working'}};}}});
    expect(result).toMatchObject({outcome:'admission_unknown',task_ref:'resume-task-timeout',native_receipt:{taskId:'resume-task-timeout',status:'working'}});
    expect(calls).toEqual(['deliver_message','compat_task']);
  });

  it.each(['human-stop','unknown','task-only'] as const)('keeps resume %s distinct from accepted',async(mode)=>{
    resumeMode=mode;
    const {url}=await listen();
    const response=await fetch(`${url}/api/sessions/opencode/${coreRef}/resume`,{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({message:'continue',humanRequested:false,inputId:`resume-${mode}`})});
    expect(response.status).toBe(mode==='human-stop'?409:503);
    const body=await response.json();
    expect(body.outcome).toBe(mode==='human-stop'?'human_hold':'admission_unknown');
    expect(body.sessionId).toBe(nativeId);
    expect(body.inputId).toBe(`resume-${mode}`);
    expect(body.ok).toBe(false);
    expect(body.admitted).toBe(false);
    expect(body.native_receipt_id).toBeUndefined();
    expect(body.native_receipt).toMatchObject(mode==='human-stop'?{code:'human_stop',effect:'none'}:mode==='unknown'?{taskId:'resume-task-1',status:'unknown'}:{});
    expect(wireCalls.filter(call=>call.tool==='deliver_message')).toEqual([expect.objectContaining({args:expect.objectContaining({mode:'queue'})})]);
  });

  it.each([
    ['immediate-human-stop','human_hold','human_stop_active'],
    ['immediate-unsupported','not_sent','unsupported_mode'],
  ] as const)('preserves immediate Rust refusal %s without task polling',async(mode,outcome,code)=>{
    resumeMode=mode;
    const {url}=await listen();
    const response=await fetch(`${url}/api/sessions/opencode/${nativeId}/resume`,{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({message:'continue',humanRequested:false,inputId:`resume-${mode}`})});
    expect(response.status).toBe(409);
    expect(await response.json()).toMatchObject({outcome,ok:false,admitted:false,sessionId:nativeId,code,native_receipt:{code,effect:'none'}});
    expect(wireCalls.filter(call=>call.tool==='deliver_message')).toEqual([expect.objectContaining({args:expect.objectContaining({mode:'queue'})})]);
    expect(wireCalls.filter(call=>call.tool==='compat_task')).toHaveLength(0);
  });

  it('rejects resume without the consumer humanRequested:false contract before a Rust call',async()=>{
    const {url}=await listen();
    const response=await fetch(`${url}/api/sessions/opencode/${nativeId}/resume`,{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({message:'continue',inputId:'resume-invalid'})});
    expect(response.status).toBe(400);
    expect(wireCalls).toHaveLength(0);
  });

  it('keeps owner STOP in front of resume and performs zero native delivery',async()=>{
    ownerMode='stopped';
    const {url}=await listen();
    const response=await fetch(`${url}/api/sessions/opencode/${nativeId}/resume`,{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({message:'continue',humanRequested:false,inputId:'resume-stopped'})});
    expect(response.status).toBe(503);
    expect(await response.json()).toMatchObject({ok:false,admitted:false,outcome:'human_hold',code:'human_stop_active',inputId:'resume-stopped'});
    expect(wireCalls.filter(call=>call.tool==='deliver_message'||call.tool==='compat_task')).toHaveLength(0);
  });

  it('rejects other harnesses and non-installed read query shapes without touching the reader',async()=>{
    const {url}=await listen();
    expect((await fetch(`${url}/api/sessions/codex/session-ref-1/progress?limit=5&history=auto`)).status).toBe(400);
    expect((await fetch(`${url}/api/sessions/opencode/session-ref-1/details?limit=5&history=auto`)).status).toBe(400);
    expect(sessionReadCalls).toHaveLength(0);
  });

  it('does not let a running local owner file mask a remote STOP',()=>{
    expect(noticePlaceOwnerNodeStatus({disarmed:false,records:[{scope:'*',forbidden:false}]})).toBe('confirmed');
    expect(noticePlaceOwnerNodeStatus({disarmed:true,records:[{scope:'*',forbidden:false}]})).toBe('stopped');
    expect(noticePlaceOwnerNodeStatus({disarmed:false,records:[{scope:'*',forbidden:true}]})).toBe('stopped');
    expect(validateNoticePlaceOwnerState({ok:true,state:{disarmed:false,records:[{scope:'*',forbidden:false}]},nodes:[
      {hostId:'server-100',status:'confirmed'},{hostId:'server-44',status:'stopped'},{hostId:'server-88',status:'confirmed'},
    ]})).toBeUndefined();
  });
  it('polls the durable receipt read without repeating create mutation',async()=>{
    wireMode='delayed-complete';
    const {url}=await listen();
    const response=await fetch(`${url}/api/automation/project-launch`,{method:'POST',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},body:JSON.stringify(input)});
    expect(await response.json()).toMatchObject({outcome:'accepted',sessionId:nativeId,session_id:nativeId,core_session_ref:coreRef});
    expect(wireCalls.filter(call=>call.tool==='session_create')).toHaveLength(1);
    expect(wireCalls.filter(call=>call.tool==='compat_task')).toHaveLength(2);
  });
  it.each(['null','throws'] as const)('keeps unavailable native identity %s UNKNOWN without leaking core IDs or repeating create',async(mode)=>{
    identityMode=mode;
    const {url}=await listen();
    const post=()=>fetch(`${url}/api/automation/project-launch`,{method:'POST',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},body:JSON.stringify(input)});
    for(let read=0;read<2;read++){
      const response=await post();
      expect(response.status).toBe(503);
      const body=await response.json();
      expect(body).toMatchObject({outcome:'admission_unknown',core_session_ref:coreRef,identity:'unknown'});
      expect(body.sessionId).toBeUndefined();
      expect(body.session_id).toBeUndefined();
      expect(body.attempts[0]).toMatchObject({core_session_ref:coreRef,identity:'unknown',result:{core_session_ref:coreRef,identity:'unknown'}});
      for(const attempt of body.attempts){
        expect(attempt.sessionId).toBeUndefined();
        expect(attempt.session_id).toBeUndefined();
        expect(attempt.result.sessionId).toBeUndefined();
        expect(attempt.result.session_id).toBeUndefined();
      }
    }
    expect(wireCalls.filter(call=>call.tool==='session_create')).toHaveLength(1);
    expect(wireCalls.filter(call=>call.tool==='deliver_message')).toHaveLength(0);
  });

  it.each(['unknown','stopped'] as const)('exposes fail-closed fleet disarm state and blocks launch for %s',async(mode)=>{
    ownerMode=mode;
    const {url}=await listen();
    const response=await fetch(`${url}/api/settings/automation/disarm`);
    expect(response.status).toBe(503);
    const denied=await fetch(`${url}/api/automation/project-launch`,{method:'POST',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},body:JSON.stringify(input)});
    expect(denied.status).toBe(503);
    expect(wireCalls).toHaveLength(0);
  });
  it('requires unique confirmed reports from each required fleet node',async()=>{
    const {url}=await listen();
    const response=await fetch(`${url}/api/settings/automation/disarm`);
    expect(response.status).toBe(200);
    expect(await response.json()).toMatchObject({ok:true,state:{disarmed:false,records:[{scope:'*',forbidden:false}]},nodes:[{hostId:'server-100',status:'confirmed'},{hostId:'server-44',status:'confirmed'},{hostId:'server-88',status:'confirmed'}]});
  });
  it('reads policy, creates once, resumes the retained Rust session, and survives facade restart',async()=>{
    const first=await listen();
    const policyResponse=await fetch(`${first.url}/api/automation/launch-policy`);
    expect(policyResponse.status).toBe(200);
    expect((await policyResponse.json()).models.opencode).toBe(NOTICEPLACE_V1_MODEL);
    const post=()=>fetch(`${first.url}/api/automation/project-launch`,{method:'POST',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},body:JSON.stringify(input)});
    const admitted=await post();
    expect(admitted.status).toBe(200);
    const admittedBody=await admitted.json();
    expect(admittedBody).toMatchObject({incidentId:facts.id,operationId:input.operation_id,outcome:'accepted',session_id:nativeId,core_session_ref:coreRef,sessionId:nativeId});
    expect(admittedBody.attempts[0]).toMatchObject({sessionId:nativeId,core_session_ref:coreRef,result:{sessionId:nativeId,session_id:nativeId,core_session_ref:coreRef}});
    await new Promise<void>(resolve=>first.server.close(()=>resolve()));
    servers=servers.filter(s=>s!==first.server);

    const second=await listen();
    // Same operation survives restart as a receipt read; no Rust mutation is replayed.
    const replay=await (await fetch(`${second.url}/api/automation/project-launch`,{method:'POST',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},body:JSON.stringify(input)})).json();
    expect(replay).toMatchObject({outcome:'accepted',session_id:nativeId,core_session_ref:coreRef});
    // New operation in the same source group delivers to the exact retained Rust session.
    const followup=await fetch(`${second.url}/api/automation/project-launch`,{method:'POST',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},body:JSON.stringify({...input,operation_id:'op-stable-43',message:`follow-up\n${JSON.stringify(facts)}`})});
    const followupResult=await followup.json();
    expect(followupResult,JSON.stringify({followupResult,wireCalls})).toMatchObject({outcome:'accepted',session_id:nativeId,core_session_ref:coreRef});
    expect(wireCalls.filter(call=>call.tool==='session_create')).toHaveLength(1);
    expect(wireCalls.filter(call=>call.tool==='deliver_message')).toHaveLength(1);
    expect(wireCalls.filter(call=>call.tool==='session_create')[0]?.args.request_key).toBe('herder-launch:opencode:op-stable-42');
    expect(wireCalls.filter(call=>call.tool==='deliver_message')[0]).toMatchObject({args:{session_ref:coreRef,mode:'queue'},key:'herder-launch:opencode:op-stable-43'});
    expect(Object.keys(wireCalls.filter(call=>call.tool==='deliver_message')[0]!.args).sort()).toEqual(['message','mode','request_key','session_ref']);
  });

  it('requires exact runtime route and bearer before any Rust tool call',async()=>{
    const {url}=await listen();
    const denied=await fetch(`${url}/api/automation/project-launch`,{method:'POST',headers:{authorization:'Bearer invalid','content-type':'application/json'},body:JSON.stringify(input)});
    expect(denied.status).toBe(403);
    const wrongModel=await fetch(`${url}/api/automation/project-launch`,{method:'POST',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},body:JSON.stringify({...input,model:'omniroute/minimax-combo-m3.1'})});
    expect(wrongModel.status).toBe(400);
  });

  it('maps the direct server’s inline session_create answer to the durable session on the launch POST',async()=>{
    wireMode='direct-inline';
    const {url}=await listen();
    const response=await fetch(`${url}/api/automation/project-launch`,{method:'POST',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},body:JSON.stringify(input)});
    expect(response.status).toBe(200);
    expect(await response.json()).toMatchObject({outcome:'accepted',sessionId:nativeId,session_id:nativeId,core_session_ref:coreRef});
    const log=new ProjectLaunchAttemptLog(join(root,'attempts.json'));
    expect(await log.attempts('/workspace/infra',input.operation_id,true)).toEqual(expect.arrayContaining([expect.objectContaining({outcome:'accepted',delivery:'accepted',result:expect.objectContaining({ok:true,created:true,sessionId:coreRef,nativeInputMessageId:'native-receipt-direct',delivery:'accepted'})})]));
    expect(wireCalls.filter(call=>call.tool==='session_create')).toHaveLength(1);
    expect(wireCalls.filter(call=>call.tool==='compat_task')).toHaveLength(0);
  });

  it('keeps Rust UNKNOWN terminal across a facade restart',async()=>{
    wireMode='unknown-create';
    const first=await listen();
    const post=()=>fetch(`${first.url}/api/automation/project-launch`,{method:'POST',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},body:JSON.stringify(input)});
    expect(await (await post()).json()).toMatchObject({outcome:'admission_unknown'});
    await new Promise<void>(resolve=>first.server.close(()=>resolve())); servers=servers.filter(s=>s!==first.server);
    const second=await listen();
    expect(await (await fetch(`${second.url}/api/automation/project-launch`,{method:'POST',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},body:JSON.stringify(input)})).json()).toMatchObject({outcome:'admission_unknown'});
    expect(wireCalls.filter(call=>call.tool==='session_create')).toHaveLength(1);
  });

  it('lets Rust HumanStop refusal hold the retained session without creating a replacement',async()=>{
    const {url}=await listen();
    const post=(operation_id:string)=>fetch(`${url}/api/automation/project-launch`,{method:'POST',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},body:JSON.stringify({...input,operation_id})});
    expect(await (await post('op-first')).json()).toMatchObject({outcome:'accepted'});
    wireMode='human-stop';
    expect(await (await post('op-after-stop')).json()).toMatchObject({outcome:'human_hold'});
    expect(wireCalls.filter(call=>call.tool==='session_create')).toHaveLength(1);
    expect(wireCalls.filter(call=>call.tool==='deliver_message')).toHaveLength(1);
  });

  it.each(['partial-create','nested-create-prompt-unknown','iserror-create-unknown','completed-without-admission'] as const)(
    'preserves confirmed create session but never upgrades %s to admitted',async(mode)=>{
      wireMode=mode;
      const {url}=await listen();
      const post=(operation_id:string)=>fetch(`${url}/api/automation/project-launch`,{method:'POST',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},body:JSON.stringify({...input,operation_id})});
      const first=await (await post('op-partial')).json();
      expect(first).toMatchObject({outcome:'admission_unknown',sessionId:nativeId,session_id:nativeId,core_session_ref:coreRef});
      const bindings=JSON.parse(await readFile(join(root,'incident-bindings.json'),'utf8'));
      expect(Object.values(bindings.groups)).toContainEqual(expect.objectContaining({sessionId:coreRef,pending:'herder-launch:opencode:op-partial'}));
      // Same unchanged source group is still fenced; it cannot create a replacement.
      const second=await (await post('op-new-after-partial')).json();
      expect(second).toMatchObject({outcome:'admission_unknown'});
      expect(wireCalls.filter(call=>call.tool==='session_create')).toHaveLength(1);
      expect(wireCalls.filter(call=>call.tool==='deliver_message')).toHaveLength(0);
    });

  it('classifies Rust human_stop code from the exact create prompt shape',async()=>{
    wireMode='human-stop';
    const {url}=await listen();
    const result=await (await fetch(`${url}/api/automation/project-launch`,{method:'POST',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},body:JSON.stringify(input)})).json();
    expect(result).toMatchObject({outcome:'human_hold',sessionId:nativeId,session_id:nativeId,core_session_ref:coreRef});
    expect(wireCalls.filter(call=>call.tool==='session_create')).toHaveLength(1);
  });
});

describe('V1 NoticePlace versioned admission lookup (GET /api/automation/project-launch)',()=>{
  const lookupKey='/workspace/infra';
  const get=(url:string,project='infra-service',operationId=input.operation_id)=>fetch(`${url}/api/automation/project-launch?project=${encodeURIComponent(project)}&operation_id=${encodeURIComponent(operationId)}`,{headers:{authorization:`Bearer ${token}`}});
  /** Seed the durable attempt log exactly as dispatchProjectLaunch records attempts. */
  async function seed(mode:'in_flight'|'accepted'|'accepted-receipt'|'resumed'|'unknown'|'succeeded'|'failed'|'rejected',operationId=input.operation_id,receiptId='native-receipt-1'):Promise<void>{
    const log=new ProjectLaunchAttemptLog(join(root,'attempts.json'));
    const inputId=attemptInputId(operationId,'opencode');
    const reserved=await log.reserve(lookupKey,operationId,{harness:'opencode',inputId,reason:'lookup seed'});
    if(mode==='in_flight')return;
    const atCompleted=new Date().toISOString();
    const base={harness:'opencode' as const,outcome:'accepted' as const,reason:'lookup seed completed',at:reserved.record.at,atCompleted,inputId,mode:'queue' as const,model:NOTICEPLACE_V1_MODEL};
    const receipt=(delivery:string,extra:Record<string,unknown>):Record<string,unknown>=>({ok:extra.ok??true,created:true,harness:'opencode',name:'noticeplace-incident',cwd:'/workspace/infra',sessionId:coreRef,inputId,delivery,...extra});
    const complete=(attempt:Record<string,unknown>)=>log.complete(lookupKey,operationId,inputId,attempt as never);
    if(mode==='accepted')await complete({...base,sessionId:coreRef,created:true,delivery:'accepted',result:receipt('accepted',{})});
    if(mode==='accepted-receipt')await complete({...base,sessionId:coreRef,created:true,delivery:'accepted',result:receipt('accepted',{nativeInputMessageId:receiptId})});
    if(mode==='resumed')await complete({...base,sessionId:coreRef,created:false,delivery:'accepted',result:receipt('accepted',{created:false,nativeInputMessageId:'native-receipt-1'})});
    if(mode==='unknown')await complete({...base,outcome:'admission_unknown',sessionId:coreRef,delivery:'admission_unknown',error:'receipt remains unknown',result:receipt('admission_unknown',{ok:false,admissionUnknown:true,pending:true,nonRetryable:true,error:'receipt remains unknown'})});
    if(mode==='succeeded')await complete({...base,sessionId:coreRef,delivery:'completed',result:receipt('completed',{turnId:'turn-1',native_receipt_id:'exec-receipt-1'})});
    if(mode==='failed')await complete({...base,sessionId:coreRef,delivery:'accepted_failed',error:'native turn failed after admission',result:receipt('accepted_failed',{ok:false,error:'native turn failed after admission'})});
    if(mode==='rejected')await complete({...base,outcome:'pre_admission_rejected',delivery:'not_attempted',error:'quota exhausted before admission',result:{ok:false,created:false,harness:'opencode',name:'noticeplace-incident',cwd:'/workspace/infra',inputId,delivery:'not_attempted',failureCode:'quota_exhausted',nonRetryable:true,error:'quota exhausted before admission'}});
  }

  it.runIf(Boolean(process.env.HERDER_PROJECTED_OWNERSHIP_FIXTURE))('returns terminal evidence from an isolated real runner HTTP payload through Rust projection',async()=>{
    const fixture=JSON.parse(await readFile(process.env.HERDER_PROJECTED_OWNERSHIP_FIXTURE!,'utf8')) as {receipt:string;messages:unknown[]};
    const port=createNoticePlaceRustAutopilotPort({async call(tool){
      if(tool==='session_list')return {sessions:[{session_ref:coreRef,address:{native_session_id:nativeId},native:{harness:'opencode',cwd:lookupKey,status:'idle'},human_stop:{held:false}}],next_cursor:null};
      if(tool==='session_messages')return {session_ref:coreRef,page:{messages:fixture.messages,complete:true,next_cursor:null}};
      throw new Error(`unexpected synthetic read ${tool}`);
    }},'opencode-instance-test','queue');
    executionRead={async read(input){const snapshot=await port.snapshot(input.sessionRef,true);return classifyNoticePlaceExecution(snapshot,input.nativeInputMessageId,input.created);}};
    await seed('accepted-receipt',input.operation_id,fixture.receipt);
    const {url}=await listen();
    const result=await (await get(url)).json();
    expect(result).toMatchObject({admission_state:'admitted',execution_state:'succeeded',execution_evidence:{user_message_id:fixture.receipt}});
    expect(result.result.text).toBe('ses_instance_first');
    expect(wireCalls).toEqual([]);
  });

  it('keeps unlinked and simulated compacted histories unknown through GET and restart',async()=>{
    const user={id:'native-receipt-1',role:'user',text:'synthetic input',created:1};
    const assistant=(id:string,phase:string)=>({id,role:'assistant',text:'synthetic reply',created:2,completed:3,partial:false,phase});
    let messages:unknown[]=[user,assistant('assistant-tool','tool-calls'),assistant('assistant-stop','stop')];
    const reads:string[]=[];
    const port=createNoticePlaceRustAutopilotPort({async call(tool,args){
      reads.push(tool);
      if(tool==='session_list')return {sessions:[{session_ref:coreRef,address:{native_session_id:nativeId},native:{harness:'opencode',cwd:lookupKey,status:'idle'},human_stop:{held:false}}],next_cursor:null};
      if(tool==='session_messages'){
        expect(args).toEqual({session_ref:coreRef,cursor:'message-read-only-v1'});
        return {session_ref:coreRef,page:{messages,complete:true,next_cursor:null}};
      }
      throw new Error(`unexpected synthetic read ${tool}`);
    }},'opencode-instance-test','queue');
    executionRead={async read(input){
      const snapshot=await port.snapshot(input.sessionRef,true);
      if(snapshot.nativeSessionId!==input.nativeSessionId||snapshot.cwd!==lookupKey)throw new Error('fixture binding mismatch');
      return classifyNoticePlaceExecution(snapshot,input.nativeInputMessageId,input.created);
    }};
    await seed('accepted-receipt');
    const original=await readFile(join(root,'attempts.json'),'utf8');
    const first=await listen();
    const assertUnknown=async(url:string)=>{
      const response=await get(url);
      expect(response.status).toBe(200);
      const body=await response.json();
      expect(body).toMatchObject({admission_state:'admitted',execution_state:'unknown',execution_evidence:{source:'rust-session-messages',revision:expect.any(String)}});
      expect(body).not.toHaveProperty('result');
    };
    await assertUnknown(first.url);
    messages=[user,{...assistant('linked-tool','tool-calls'),input_message_ids:['native-receipt-1'],execution_turn_id:'turn-1'},{...assistant('linked-stop','stop'),input_message_ids:['native-receipt-1'],execution_turn_id:'turn-1'}];
    const linked=await get(first.url);
    expect(await linked.json()).toMatchObject({admission_state:'admitted',execution_state:'succeeded',result:{text:'synthetic reply'},execution_evidence:{user_message_id:'native-receipt-1',assistant_message_id:'linked-stop'}});
    messages=[{id:'other-user',role:'user',text:'other input',created:1},{id:'another-user',role:'user',text:'another input',created:2},assistant('misleading-stop','stop')];
    await assertUnknown(first.url);
    await new Promise<void>(resolve=>first.server.close(()=>resolve()));
    messages=[assistant('compacted-stop','stop')]; // Simulates missing input after compaction, not native compaction itself.
    const restarted=await listen();
    await assertUnknown(restarted.url);
    expect(await readFile(join(root,'attempts.json'),'utf8')).toBe(original);
    expect(reads).toEqual(['session_list','session_messages','session_list','session_messages','session_list','session_messages','session_list','session_messages']);
    expect(wireCalls).toEqual([]);
  });

  it('reads only the exact persisted operation receipt after restart, without touching admission',async()=>{
    const read=vi.fn(async()=>({execution_state:'succeeded',result:{text:'done'},execution_evidence:{user_message_id:'native-receipt-1',assistant_message_id:'a1',revision:'r1',source:'rust-session-messages'}}));
    executionRead={read};
    const first=await listen();
    await fetch(`${first.url}/api/automation/project-launch`,{method:'POST',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},body:JSON.stringify(input)});
    const before=await readFile(join(root,'attempts.json'),'utf8');
    const restarted=await listen();
    expect(await (await get(restarted.url)).json()).toMatchObject({schema_version:1,execution_state:'succeeded',result:{text:'done'}});
    expect(read).toHaveBeenCalledWith({sessionRef:coreRef,nativeSessionId:nativeId,nativeInputMessageId:'native-receipt-1',created:true});
    expect(await readFile(join(root,'attempts.json'),'utf8')).toBe(before);
    await get(restarted.url,'infra-service','missing');
    await get(restarted.url,'/workspace/other-project',input.operation_id);
    await fetch(`${restarted.url}/api/automation/project-launch?project=infra-service&operation_id=${input.operation_id}`,{headers:{authorization:'Bearer invalid'}});
    expect(read).toHaveBeenCalledTimes(1);
  });

  it('threads the durable created flag fail-closed so a resumed session cannot correlate by cardinality',async()=>{
    const read=vi.fn(async(_input:{sessionRef:string;nativeSessionId:string;nativeInputMessageId:string;created:boolean})=>({execution_state:'unknown'})); executionRead={read};
    const {url}=await listen();
    await seed('resumed');
    expect(await (await get(url)).json()).toMatchObject({execution_state:'unknown'});
    expect(read).toHaveBeenCalledWith({sessionRef:coreRef,nativeSessionId:nativeId,nativeInputMessageId:'native-receipt-1',created:false});
  });

  it('passes each operation’s own receipt when they share one session',async()=>{
    const read=vi.fn(async(_input:{sessionRef:string;nativeSessionId:string;nativeInputMessageId:string})=>({execution_state:'unknown'})); executionRead={read};
    const {url}=await listen();
    const post=(operation_id:string)=>fetch(`${url}/api/automation/project-launch`,{method:'POST',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},body:JSON.stringify({...input,operation_id})});
    await post('first-operation'); await post('second-operation');
    await get(url,'infra-service','first-operation'); await get(url,'infra-service','second-operation');
    expect(read.mock.calls.map(([value])=>value.nativeInputMessageId)).toEqual(['native-receipt-1','native-receipt-2']);
  });

  it('does not call the execution reader without a durable native receipt',async()=>{
    const read=vi.fn(async()=>({execution_state:'succeeded'})); executionRead={read};
    const {url}=await listen(); await seed('accepted');
    expect(await (await get(url)).json()).toMatchObject({execution_state:'unknown'});
    expect(read).not.toHaveBeenCalled();
  });

  it('returns unknown when the execution snapshot fails',async()=>{
    executionRead={read:async()=>{throw new Error('private provider details');}};
    const {url}=await listen();
    await fetch(`${url}/api/automation/project-launch`,{method:'POST',headers:{authorization:`Bearer ${token}`,'content-type':'application/json'},body:JSON.stringify(input)});
    const body=await (await get(url)).json();
    expect(body).toMatchObject({execution_state:'unknown'});
    expect(JSON.stringify(body)).not.toContain('private provider details');
  });

  it('requires the same Notice Place bearer and an exact project/operation query',async()=>{
    const {url}=await listen();
    const anonymous=await fetch(`${url}/api/automation/project-launch?project=infra-service&operation_id=${input.operation_id}`);
    expect(anonymous.status).toBe(403);
    const wrong=await fetch(`${url}/api/automation/project-launch?project=infra-service&operation_id=${input.operation_id}`,{headers:{authorization:'Bearer invalid'}});
    expect(wrong.status).toBe(403);
    const missingOperation=await fetch(`${url}/api/automation/project-launch?project=infra-service`,{headers:{authorization:`Bearer ${token}`}});
    expect(missingOperation.status).toBe(400);
    const missingProject=await fetch(`${url}/api/automation/project-launch?operation_id=${input.operation_id}`,{headers:{authorization:`Bearer ${token}`}});
    expect(missingProject.status).toBe(400);
    const duplicate=await fetch(`${url}/api/automation/project-launch?project=other&project=infra-service&operation_id=${input.operation_id}`,{headers:{authorization:`Bearer ${token}`}});
    expect(duplicate.status).toBe(400);
    expect(wireCalls).toHaveLength(0);
  });

  it('rejects malformed or misbound durable attempts before exposing evidence',async()=>{
    const {url}=await listen();
    for(const rows of [[],[{}],[{harness:'opencode',outcome:'accepted',reason:'seed',at:new Date().toISOString(),inputId:attemptInputId('other','opencode'),sessionId:'private'}]]){
      await writeFile(join(root,'attempts.json'),JSON.stringify({version:1,projects:{[lookupKey]:{[input.operation_id]:rows}}}));
      expect((await get(url)).status).toBe(503);
    }
  });

  it('does not report absence when the durable log format is unrecognized',async()=>{
    const {url}=await listen();
    await writeFile(join(root,'attempts.json'),JSON.stringify({version:2,projects:{}}));
    expect((await get(url)).status).toBe(503);
  });

  it('returns 404 only for the authoritative absence of this exact key and operation',async()=>{
    const {url}=await listen();
    const absent=await get(url,'infra-service','op-never-recorded');
    expect(absent.status).toBe(404);
    expect(await absent.json()).toMatchObject({schema_version:1});
    await seed('accepted');
    const otherOperation=await get(url,'infra-service','op-other-recorded');
    expect(otherOperation.status).toBe(404);
    expect(wireCalls).toHaveLength(0);
  });

  it('resolves aliases through the same canonical key and never discloses another key',async()=>{
    const {url}=await listen();
    await seed('accepted');
    for(const project of ['infra-service','/workspace/infra']){
      const response=await get(url,project);
      expect(response.status,project).toBe(200);
      expect((await response.json()).canonical_project_key).toBe('/workspace/infra');
    }
    // A contained folder keeps its own durable key, and a foreign project has none:
    // neither may disclose the record of '/workspace/infra'.
    for(const project of ['/workspace/infra/sub','/workspace/other-project']){
      const foreign=await get(url,project);
      expect(foreign.status,project).toBe(404);
      expect(await foreign.json()).toMatchObject({schema_version:1});
    }
  });

  it('maps a durable in_flight reservation to admitting and the accepted receipt to admitted',async()=>{
    const {url}=await listen();
    await seed('in_flight');
    const inflight=await (await get(url)).json();
    expect(inflight).toMatchObject({schema_version:1,canonical_project_key:'/workspace/infra',operation_id:input.operation_id,admission_state:'admitting',execution_state:'unknown',source:'durable-attempt-log'});
    expect(inflight.session).toBeUndefined();
    expect(inflight.result).toBeUndefined();
    await seed('accepted');
    const admitted=await (await get(url)).json();
    expect(admitted).toMatchObject({admission_state:'admitted',execution_state:'unknown',session:{harness:'opencode',id:nativeId,core_session_ref:coreRef}});
    expect(admitted.result).toBeUndefined();
  });

  it('omits session identity when the native id cannot be proven',async()=>{
    identityMode='null';
    const {url}=await listen();
    await seed('accepted');
    const body=await (await get(url)).json();
    expect(body).toMatchObject({admission_state:'admitted',execution_state:'unknown',core_session_ref:coreRef});
    expect(body.session).toBeUndefined();
  });

  it('reports unknown admission as unknown execution that never authorizes resend',async()=>{
    const {url}=await listen();
    await seed('unknown','op-unknown-admission');
    const body=await (await get(url,'infra-service','op-unknown-admission')).json();
    expect(body).toMatchObject({admission_state:'unknown',execution_state:'unknown'});
    expect(body.result).toBeUndefined();
  });

  it('maps a definite pre-admission rejection to not_started with no execution',async()=>{
    const {url}=await listen();
    await seed('rejected','op-rejected-admission');
    const body=await (await get(url,'infra-service','op-rejected-admission')).json();
    expect(body).toMatchObject({admission_state:'not_started',execution_state:'unknown'});
    expect(body.session).toBeUndefined();
    expect(body.result).toBeUndefined();
  });

  it('does not mistake delivery receipts for authoritative execution outcomes',async()=>{
    const {url}=await listen();
    await seed('succeeded');
    const succeeded=await (await get(url)).json();
    expect(succeeded).toMatchObject({admission_state:'admitted',execution_state:'unknown'});
    expect(succeeded.result).toBeUndefined();
    await seed('failed','op-failed-execution');
    const failed=await (await get(url,'infra-service','op-failed-execution')).json();
    expect(failed).toMatchObject({admission_state:'admitted',execution_state:'unknown'});
    expect(failed.error).toBeUndefined();
    expect(failed.result).toBeUndefined();
  });

  it('never infers success from idle or live native session state',async()=>{
    const nativeReads:Array<unknown>=[];
    const {url}=await listen({async read(input){nativeReads.push(input);return {status:200,body:{session:{id:coreRef,harness:'opencode',status:'idle'},details:{messages:[]}}};}});
    await seed('accepted');
    const body=await (await get(url)).json();
    expect(body).toMatchObject({admission_state:'admitted',execution_state:'unknown'});
    expect(body.result).toBeUndefined();
    expect(body.error).toBeUndefined();
    expect(nativeReads).toHaveLength(0);
  });
});
