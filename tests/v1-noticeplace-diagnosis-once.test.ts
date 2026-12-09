import {mkdir,mkdtemp,rm} from 'node:fs/promises';
import {join} from 'node:path';
import type {Server} from 'node:http';
import {afterEach,beforeEach,describe,expect,it,vi} from 'vitest';
import {AutomationLaunchPolicyStore} from '../src/automation-launch-policy.js';
import {ProjectLaunchAttemptLog} from '../src/automation/project-launch-dispatch.js';
import {createNoticePlaceSessionRead} from '../src/automation/v1-noticeplace-session-read.js';
import {createV1NoticePlaceServer} from '../src/v1-noticeplace-server.js';
import {NOTICEPLACE_V1_MODEL} from '../src/automation/v1-noticeplace-launch.js';

let root:string,server:Server|undefined;
beforeEach(async()=>{await mkdir(join(process.cwd(),'.tmp'),{recursive:true});root=await mkdtemp(join(process.cwd(),'.tmp/diagnosis-once-'));vi.stubEnv('NOTICEPLACE_HEALTH_LAUNCH_TOKEN','once-fixture');});
afterEach(async()=>{if(server)await new Promise<void>(resolve=>server!.close(()=>resolve()));server=undefined;vi.unstubAllEnvs();await rm(root,{recursive:true,force:true});});
const cwd='/workspace/diagnosis';
const body={execution_mode:'diagnosis_once',purpose:'noticeplace.health-analysis',project:'service',cwd,message:'Read-only diagnostic report',incident_id:'incident:original',operation_id:'operation:original',harness:'opencode',model:NOTICEPLACE_V1_MODEL};
async function fixture(){
  const policyStore=new AutomationLaunchPolicyStore(join(root,'policy.json'));
  await policyStore.replace({version:1,allowedHarnesses:['opencode'],preferredHarness:'opencode',models:{opencode:NOTICEPLACE_V1_MODEL},projectRoutes:{}});
  const attempts=new ProjectLaunchAttemptLog(join(root,'attempts.json'));
  let records:Array<{scope:string;forbidden:boolean}>=[{scope:'*',forbidden:false}];
  const runner=vi.fn(async(request:any)=>({ok:true,created:true,harness:'opencode',name:'diagnosis',cwd,sessionId:'session:fresh',inputId:request.inputId,delivery:'accepted' as const,nativeReceiptId:'msg_initial'}));
  const resume=vi.fn();
  const read=vi.fn(async(name:string)=>name==='session_list'?{sessions:[{
    session_ref:'session:fresh',address:{native_session_id:'ses_fresh'},human_stop:{held:false},
    native:{id:'ses_fresh',harness:'opencode',cwd,status:'idle',title:'diagnosis',hostId:'localhost',
      lastActivity:'2026-12-09T18:00:00Z',needsPermission:false,model:NOTICEPLACE_V1_MODEL},
  }]}:{session_ref:'session:fresh',page:{messages:[
    {id:'answer',role:'assistant',created:20,phase:'stop',text:'diagnostic result'},
    {id:'msg_initial',role:'user',created:10,text:'read only'},
  ],complete:true,next_cursor:null}});
  const sessionRead=createNoticePlaceSessionRead({port:{call:read},instanceRef:'opencode-noticeplace-local',cwd,
    diagnosisAdmission:sessionId=>new ProjectLaunchAttemptLog(join(root,'attempts.json')).freshSessionAdmission(sessionId)});

  server=createV1NoticePlaceServer({executionMode:'diagnosis_once',policyStore,attempts,runner,
    ownerState:{read:async()=>({ok:true,state:{disarmed:false,records},nodes:['server-100','server-44','server-88'].map(hostId=>({hostId,status:'confirmed'}))})},
    sessionRead,identity:{toCoreRef:async()=> 'session:fresh',toNativeId:async()=> 'ses_fresh'},resume:{call:resume,deliveryMode:'queue'}});
  await new Promise<void>(resolve=>server!.listen(0,'127.0.0.1',resolve));
  const address=server.address();if(!address||typeof address==='string')throw new Error('test socket unavailable');
  const url=`http://127.0.0.1:${address.port}`;
  const post=async(input:unknown=body)=>fetch(`${url}/api/automation/project-launch`,{method:'POST',headers:{Authorization:'Bearer once-fixture','content-type':'application/json'},body:JSON.stringify(input)});
  return {url,post,runner,resume,attempts,read,setRecords:(next:typeof records)=>{records=next;}};
}
describe('explicit diagnosis_once facade',()=>{
  it('admits one fresh initial turn without arming unsafe automatic continuation',async()=>{
    const f=await fixture();const response=await f.post();
    expect(response.status).toBe(200);
    expect(await response.json()).toMatchObject({outcome:'accepted',sessionId:'ses_fresh',core_session_ref:'session:fresh',execution_mode:'diagnosis_once',autopilot_armed:false,automatic_continuation:{available:false,reason:'native_idle_turn_admission_unavailable'}});
    expect(f.runner).toHaveBeenCalledTimes(1);expect(f.runner.mock.calls[0][0].incidentRouting).toBe(false);
    expect(await f.attempts.freshSessionAdmission('session:fresh')).toMatchObject({operationId:body.operation_id,nativeReceiptId:'msg_initial'});
  });
  it('replays the stable original result without another create',async()=>{
    const f=await fixture();await f.post();const response=await f.post();
    expect((await response.json()).sessionId).toBe('ses_fresh');expect(f.runner).toHaveBeenCalledTimes(1);
  });
  it('reconstructs observer evidence from the accepted ledger without a second native input',async()=>{
    const f=await fixture();await f.post();
    for(const kind of ['progress','details']) {
      const limit=kind==='progress'?5:1;
      const response=await fetch(`${f.url}/api/sessions/opencode/ses_fresh/${kind}?limit=${limit}&history=auto&operationId=forged`);
      expect(response.status).toBe(200);
      expect(await response.json()).toMatchObject({nativeSessionId:'ses_fresh',session:{id:'ses_fresh',status:'idle'},
        diagnosis:{operationId:body.operation_id,nativeReceiptId:'msg_initial',terminal:true}});
    }
    expect(f.runner).toHaveBeenCalledTimes(1);
    expect(f.read.mock.calls.every(([tool])=>tool==='session_list'||tool==='session_messages')).toBe(true);
    expect(f.resume).not.toHaveBeenCalled();
  });
  it('refuses an unproven observer read before any native admission',async()=>{
    const f=await fixture();
    const response=await fetch(`${f.url}/api/sessions/opencode/ses_fresh/progress?limit=5&history=auto`);
    expect(response.status).toBe(503);expect(f.runner).not.toHaveBeenCalled();
  });
  it('refuses unmarked repair callers before native admission',async()=>{
    const f=await fixture();const {execution_mode,...legacy}=body;const response=await f.post(legacy);
    expect(response.status).toBe(409);expect(await response.json()).toMatchObject({code:'execution_mode_required',effect:'none'});expect(f.runner).not.toHaveBeenCalled();
  });
  it.each(['*',cwd])('honors current owner STOP for %s before create',async(scope)=>{
    const f=await fixture();f.setRecords(scope==='*'?[{scope:'*',forbidden:true}]:[{scope:'*',forbidden:false},{scope,forbidden:true}]);
    expect((await f.post()).status).toBe(503);expect(f.runner).not.toHaveBeenCalled();
  });
  it('refuses resume and automatic arm with a typed no-effect capability result',async()=>{
    const f=await fixture();
    for(const [path,method,value] of [['/api/sessions/opencode/ses_fresh/resume','POST',{message:'continue',humanRequested:false,inputId:'never'}],['/api/autopilot/sessions/opencode/ses_fresh','PUT',{enabled:true,cwd}]] as const){
      const response=await fetch(f.url+path,{method,headers:{'content-type':'application/json'},body:JSON.stringify(value)});
      expect(response.status).toBe(409);expect(await response.json()).toMatchObject({code:'automatic_continuation_unavailable',effect:'none'});
    }
    expect(f.resume).not.toHaveBeenCalled();expect(f.runner).not.toHaveBeenCalled();
  });
});
