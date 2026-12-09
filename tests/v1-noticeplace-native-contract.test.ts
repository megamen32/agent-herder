import { describe, expect, it, vi } from 'vitest';
import { createNoticePlaceRustRunner, type NoticePlaceRustToolPort } from '../src/automation/v1-noticeplace-rust.js';
import { NOTICEPLACE_V1_MODEL } from '../src/automation/v1-noticeplace-launch.js';

const instance={instanceRef:'opencode-noticeplace-local',harness:'opencode' as const,model:NOTICEPLACE_V1_MODEL,cwd:'/srv/diagnosis',deliveryMode:'queue' as const};
const input={harness:'opencode' as const,cwd:instance.cwd,message:'Read the incident and report evidence only.',model:instance.model,mode:'sync' as const,inputId:'notice-diagnosis:stable-original'};
const confirmed={create:{effect:'confirmed',session_ref:'session:exact'},prompt:{effect:'confirmed',outcome:'confirmed',native_receipt_id:'native:initial'}};
function runner(response:unknown){
  const call=vi.fn(async(tool:string)=>{if(tool!=='session_create')throw new Error('ordinary clients must not call retired task tools');return response;});
  return {call,run:createNoticePlaceRustRunner({port:{call} as NoticePlaceRustToolPort,instance,incidentRouter:{} as never})};
}

describe('current native MCP initial diagnosis contract',()=>{
  it('accepts the ordinary completed create/prompt receipt without requiring removed compat_task',async()=>{
    const {call,run}=runner({structuredContent:confirmed,isError:false});
    const result=await run(input);
    expect(result).toMatchObject({ok:true,created:true,sessionId:'session:exact',inputId:input.inputId,delivery:'accepted'});
    expect(call.mock.calls.map(row=>row[0])).toEqual(['session_create']);
    expect(call).toHaveBeenCalledWith('session_create',{instance_ref:instance.instanceRef,prompt:input.message,model:instance.model,request_key:input.inputId,on_complete:'none'},input.inputId);
  });
  it('preserves a created session when the initial prompt has an unknown outcome',async()=>{
    const {call,run}=runner({structuredContent:{...confirmed,prompt:{effect:'unknown',code:'outcome_unknown'}},isError:true});
    expect(await run(input)).toMatchObject({ok:false,created:true,sessionId:'session:exact',delivery:'admission_unknown',admissionUnknown:true});
    expect(call).toHaveBeenCalledTimes(1);
  });
  it('preserves definitive HumanStop instead of classifying a completed refusal as unknown',async()=>{
    const {call,run}=runner({isError:true,structuredContent:{create:{effect:'none'},prompt:{effect:'none',code:'human_stop_active'}}});
    expect(await run(input)).toMatchObject({ok:false,created:false,delivery:'not_attempted'});
    expect(call).toHaveBeenCalledTimes(1);
  });
  it('does not turn a success-shaped wrapper without prompt admission into success',async()=>{
    const {call,run}=runner({structuredContent:{create:confirmed.create,prompt:{effect:'unknown'},ok:true}});
    expect(await run(input)).toMatchObject({ok:false,created:true,sessionId:'session:exact',delivery:'admission_unknown'});
    expect(call).toHaveBeenCalledTimes(1);
  });
  it('rejects a workspace different from the configured native owner before admission',async()=>{
    const {call,run}=runner({structuredContent:confirmed});
    expect(await run({...input,cwd:'/other'})).toMatchObject({ok:false,delivery:'not_attempted'});
    expect(call).not.toHaveBeenCalled();
  });
});


it('retains the exact native input receipt in durable named-session results',async()=>{
  const port={call:vi.fn(async()=>({structuredContent:{create:{effect:'confirmed',session_ref:'session:fresh'},prompt:{outcome:'confirmed',native_receipt_id:'ahap-receipt:v1:{"kind":"message","native_id":"msg_initial"}'}}}))};
  const runner=createNoticePlaceRustRunner({port,instance,incidentRouter:{} as never});
  const result=await runner(input);
  expect(result).toMatchObject({ok:true,nativeReceiptId:'ahap-receipt:v1:{"kind":"message","native_id":"msg_initial"}'});
});


it('reads a pending initial create through its standard task without resubmitting',async()=>{
  const call=vi.fn(async()=>({structuredContent:{create:{effect:'confirmed',session_ref:'session:exact'},prompt:{effect:'pending',status:'working'},task_ref:'create:once'}}));
  const readTask=vi.fn(async()=>({taskId:'create:once',resultType:'complete',status:'completed',result:{structuredContent:confirmed}}));
  const run=createNoticePlaceRustRunner({port:{call,readTask},instance,incidentRouter:{} as never});
  expect(await run(input)).toMatchObject({ok:true,sessionId:'session:exact',nativeReceiptId:'native:initial'});
  expect(call).toHaveBeenCalledTimes(1);expect(readTask).toHaveBeenCalledWith('create:once');
});
