import {mkdtemp,mkdir,writeFile,rm} from 'node:fs/promises';
import {join} from 'node:path';
import {beforeEach,afterEach,expect,it,vi} from 'vitest';
import {createNoticePlaceDiagnosisRuntime} from '../src/automation/v1-noticeplace-diagnosis-runtime.js';
import {NOTICEPLACE_V1_MODEL} from '../src/automation/v1-noticeplace-launch.js';
import {AutomationLaunchPolicyStore} from '../src/automation-launch-policy.js';
let root:string;
beforeEach(async()=>{await mkdir(join(process.cwd(),'.tmp'),{recursive:true});root=await mkdtemp(join(process.cwd(),'.tmp/diagnosis-runtime-'));vi.stubEnv('AGENT_HERDER_HTTP_TOKEN','native-fixture');vi.stubEnv('NOTICEPLACE_HEALTH_LAUNCH_TOKEN','notice-fixture');});
afterEach(async()=>{vi.unstubAllEnvs();await rm(root,{recursive:true,force:true});});
async function fixture(){
  const ownerProfileFile=join(root,'owner.json');
  const owner={kind:'opencode',instance:'opencode-noticeplace-local',node:'roomhacker-server-100',cwd:'/workspace/diagnosis',ahap_base_url:'http://127.0.0.1:4095'};
  await writeFile(ownerProfileFile,JSON.stringify({owner}),{mode:0o400});
  const policyPath=join(root,'policy.json');await new AutomationLaunchPolicyStore(policyPath).replace({version:1,allowedHarnesses:['opencode'],preferredHarness:'opencode',models:{opencode:NOTICEPLACE_V1_MODEL},projectRoutes:{}});
  const config={executionMode:'diagnosis_once' as const,noticeplaceBearerEnv:'NOTICEPLACE_HEALTH_LAUNCH_TOKEN',noticeplaceEnvFile:join(root,'environment'),policyPath,stateDirectory:join(root,'state'),cwd:owner.cwd,ownerProfileFile,mcp:{endpoint:'http://127.0.0.1:18787/mcp',publicOrigin:'https://agent.bezrabotnyi.com',bearerEnv:'AGENT_HERDER_HTTP_TOKEN'},instance:{instanceRef:owner.instance,harness:'opencode' as const,model:NOTICEPLACE_V1_MODEL,deliveryMode:'queue' as const,baseUrl:owner.ahap_base_url}};
  const call=vi.fn(async(name:string)=>name==='discover_instances'?{complete:true,instances:[{instance_ref:owner.instance,harness:'opencode',node_ref:owner.node}]}:name==='discover_models'?{instance_ref:owner.instance,harness:'opencode',models:[NOTICEPLACE_V1_MODEL]}:{sessions:[],complete:true});
  const port={call,readTask:vi.fn(),readOwnerState:vi.fn(),close:vi.fn()};
  return {config,call,port,owner};
}
it('composes only initial native create and exact readback, without restoring legacy autopilots',async()=>{
  const f=await fixture();const runtime=await createNoticePlaceDiagnosisRuntime(f.config,{port:f.port});
  expect(runtime.executionMode).toBe('diagnosis_once');expect(runtime.autopilot).toBeUndefined();
  expect(f.call.mock.calls.map(row=>row[0])).toEqual(['discover_instances','discover_models']);
});
it('refuses a configured cwd that differs from the protected native owner before any mutation',async()=>{
  const f=await fixture();f.config.cwd='/foreign';
  await expect(createNoticePlaceDiagnosisRuntime(f.config,{port:f.port})).rejects.toThrow('noticeplace_native_owner_binding_mismatch');
  expect(f.call).not.toHaveBeenCalled();
});
it('refuses an unavailable configured model without silently choosing another',async()=>{
  const f=await fixture();f.call.mockImplementation(async(name:string)=>name==='discover_instances'?{complete:true,instances:[{instance_ref:f.owner.instance,harness:'opencode',node_ref:f.owner.node}]}:{instance_ref:f.owner.instance,harness:'opencode',models:['other']});
  await expect(createNoticePlaceDiagnosisRuntime(f.config,{port:f.port})).rejects.toThrow('noticeplace_native_model_unavailable');
  expect(f.call.mock.calls.every(row=>row[0].startsWith('discover_'))).toBe(true);
});
