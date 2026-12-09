import {readFile,stat} from 'node:fs/promises';
import {dirname,join,resolve} from 'node:path';
import {AutomationLaunchPolicyStore} from '../automation-launch-policy.js';
import {ProjectLaunchAttemptLog} from './project-launch-dispatch.js';
import {createNoticePlaceRustRunner,createNoticePlaceIncidentRouter} from './v1-noticeplace-rust.js';
import {NoticePlaceMcpPort,type NoticePlaceMcpOptions} from './v1-noticeplace-mcp.js';
import {createExistingNoticePlaceOwnerStateProvider} from './v1-noticeplace-owner-state.js';
import {createNoticePlaceSessionRead} from './v1-noticeplace-session-read.js';
import {NOTICEPLACE_V1_MODEL} from './v1-noticeplace-launch.js';
import {isSecretMarker} from '../web/settings-store.js';

export type NoticePlaceDiagnosisConfig={
  executionMode:'diagnosis_once';noticeplaceBearerEnv:string;noticeplaceEnvFile:string;
  policyPath:string;stateDirectory:string;cwd:string;ownerProfileFile:string;
  mcp:NoticePlaceMcpOptions&{bearerEnv:string};
  instance:{instanceRef:string;harness:'opencode';model:typeof NOTICEPLACE_V1_MODEL;deliveryMode:'start'|'queue';baseUrl:string};
};
type NativePort=Pick<NoticePlaceMcpPort,'call'|'readTask'|'readOwnerState'|'close'>;
function object(value:unknown):Record<string,unknown>{
  if(!value||typeof value!=='object'||Array.isArray(value))throw new Error('noticeplace_native_contract_invalid');
  return value as Record<string,unknown>;
}
async function protectedJson(path:string):Promise<Record<string,unknown>>{
  const info=await stat(path);
  if(!info.isFile()||![0o400,0o600].includes(info.mode&0o777)||info.uid!==process.getuid?.())throw new Error('noticeplace_protected_profile_invalid');
  return object(JSON.parse(await readFile(path,'utf8')));
}
async function tokenReference(key:string,envFile:string):Promise<string>{
  if(!/^[A-Z][A-Z0-9_]+$/u.test(key))throw new Error('noticeplace_token_reference_invalid');
  let value=process.env[key];
  if(value&&isSecretMarker(value)){
    const secrets=object((await protectedJson(join(dirname(envFile),'secrets.json'))).secrets);
    value=typeof secrets[key]==='string'?secrets[key] as string:undefined;
  }
  if(!value?.trim()||isSecretMarker(value)||/[\r\n\0]/u.test(value))throw new Error('noticeplace_token_reference_unavailable');
  return value;
}

/** One fresh read-only diagnostic turn. No completion subscription, continuation writer, or legacy autopilot restore. */
export async function createNoticePlaceDiagnosisRuntime(config:NoticePlaceDiagnosisConfig,dependencies:{port?:NativePort}={}){
  if(config.executionMode!=='diagnosis_once'||config.instance.instanceRef!=='opencode-noticeplace-local'
    ||config.instance.harness!=='opencode'||config.instance.model!==NOTICEPLACE_V1_MODEL)throw new Error('noticeplace_instance_pin_mismatch');
  const owner=object((await protectedJson(config.ownerProfileFile)).owner);
  if(owner.kind!=='opencode'||owner.instance!==config.instance.instanceRef||owner.cwd!==resolve(config.cwd)
    ||owner.ahap_base_url!==config.instance.baseUrl||typeof owner.node!=='string')throw new Error('noticeplace_native_owner_binding_mismatch');
  const nativeToken=await tokenReference(config.mcp.bearerEnv,config.noticeplaceEnvFile);
  // The HTTP facade uses the existing dedicated NoticePlace authorization name.
  if(config.noticeplaceBearerEnv!=='NOTICEPLACE_HEALTH_LAUNCH_TOKEN')throw new Error('noticeplace_bearer_binding_mismatch');
  process.env[config.noticeplaceBearerEnv]=await tokenReference(config.noticeplaceBearerEnv,config.noticeplaceEnvFile);
  const mcp=dependencies.port??new NoticePlaceMcpPort(async()=>nativeToken,undefined,undefined,config.mcp);
  const instances=object(await mcp.call('discover_instances',{node_ref:owner.node}));
  const matches=Array.isArray(instances.instances)?instances.instances.map(object).filter(row=>row.instance_ref===config.instance.instanceRef&&row.harness==='opencode'&&row.node_ref===owner.node):[];
  if(instances.complete!==true||matches.length!==1)throw new Error('noticeplace_native_owner_unavailable');
  const models=object(await mcp.call('discover_models',{instance_ref:config.instance.instanceRef}));
  if(models.instance_ref!==config.instance.instanceRef||models.harness!=='opencode'||!Array.isArray(models.models)||!models.models.includes(config.instance.model))throw new Error('noticeplace_native_model_unavailable');
  const stateDir=resolve(config.stateDirectory),cwd=resolve(config.cwd);
  const instance={...config.instance,cwd};
  const port={call:(tool:string,args:Record<string,unknown>)=>mcp.call(tool,args),readTask:(taskRef:string)=>mcp.readTask(taskRef)};
  const policyStore=new AutomationLaunchPolicyStore(resolve(config.policyPath));
  if((await policyStore.load()).kind!=='valid')throw new Error('noticeplace_launch_policy_unavailable');
  // A separate once ledger cannot mistake a historical repair session for a new diagnostic turn.
  const attempts=new ProjectLaunchAttemptLog(join(stateDir,'diagnosis-once-attempts.json'));
  const baseRunner=createNoticePlaceRustRunner({port,instance,incidentRouter:createNoticePlaceIncidentRouter(join(stateDir,'unused-diagnosis-router.json'),port,instance)});
  const runner:typeof baseRunner=request=>baseRunner({...request,incidentRouting:false});
  const sessionRead=createNoticePlaceSessionRead({port,instanceRef:instance.instanceRef,cwd,diagnosisAdmission:sessionRef=>attempts.freshSessionAdmission(sessionRef)});
  const rows=async()=>{
    const found:Array<Record<string,unknown>>=[];let cursor:string|undefined;const seen=new Set<string>();
    for(let i=0;i<16;i++){
      const page=object(await mcp.call('session_list',{instance_ref:instance.instanceRef,...(cursor?{cursor}:{})}));
      if(!Array.isArray(page.sessions))throw new Error('noticeplace_native_sessions_unknown');
      found.push(...page.sessions.map(object));
      if(page.next_cursor==null)return found;
      if(typeof page.next_cursor!=='string'||seen.has(page.next_cursor))throw new Error('noticeplace_native_cursor_invalid');
      cursor=page.next_cursor;seen.add(cursor);
    }
    throw new Error('noticeplace_native_sessions_incomplete');
  };
  const exact=async(id:string,nativeAllowed:boolean)=>{
    const matches=(await rows()).filter(row=>{
      const native=object(row.native),address=object(row.address);
      return native.harness==='opencode'&&native.cwd===cwd&&(row.session_ref===id||nativeAllowed&&address.native_session_id===id);
    });
    return matches.length===1?matches[0]:undefined;
  };
  return {executionMode:'diagnosis_once' as const,policyStore,attempts,runner,
    ownerState:createExistingNoticePlaceOwnerStateProvider({localRead:()=>mcp.readOwnerState()}),sessionRead,
    identity:{toCoreRef:async(id:string)=>{const row=await exact(id,true);return typeof row?.session_ref==='string'?row.session_ref:null;},
      toNativeId:async(id:string)=>{const row=await exact(id,false);return row?String(object(row.address).native_session_id??'')||null:null;}},
    resume:{deliveryMode:config.instance.deliveryMode,...port},autopilot:undefined,close:()=>mcp.close()};
}
