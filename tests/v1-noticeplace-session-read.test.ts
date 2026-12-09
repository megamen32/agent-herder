import { describe, expect, it, vi } from 'vitest';
import { createNoticePlaceSessionRead } from '../src/automation/v1-noticeplace-session-read.js';

function fixture() {
  const row = {session_ref:'session:repair',address:{native_session_id:'ses_native'},human_stop:{held:false},
    native:{id:'ses_native',harness:'opencode',cwd:'/project',status:'idle',title:'Repair',hostId:'localhost',
      lastActivity:'2026-11-08T19:00:00Z',needsPermission:false,model:'minimax-coding-plan/MiniMax-M3.1-Flash'}};
  const page = {session_ref:'session:repair',page:{messages:[{id:'msg_1',role:'assistant',text:'{"status":"fixed"}'}],complete:false}};
  const call = vi.fn(async (name:string,_args:Record<string,unknown>):Promise<unknown> => name==='session_list'?{sessions:[row]}:page);
  return {row,page,call,reader:createNoticePlaceSessionRead({port:{call},instanceRef:'opencode-noticeplace-local',cwd:'/project'})};
}
describe('NoticePlace ordinary session reads through Rust',()=>{
  it('returns helper-compatible details and stable progress without claiming full history',async()=>{
    const f=fixture();
    const details:any=await f.reader.read('session:repair','details');
    expect(details.session.id).toBe('session:repair');
    expect(details.nativeSessionId).toBe('ses_native');
    expect(details.messages[0]).toMatchObject({role:'assistant',text:'{"status":"fixed"}',parts:[]});
    expect(details.history.complete).toBe(false);
    const progress:any=await f.reader.read('session:repair','progress');
    expect(progress.session.status).toBe('idle');
    expect(progress.fingerprint).toMatch(/^progress:/);
    expect(await f.reader.read('session:repair','progress')).toEqual(progress);
    expect(f.call.mock.calls.every(([name])=>name==='session_list'||name==='session_messages')).toBe(true);
  });
  it.each(['native','cwd','harness','status','hold','ref'])('rejects contradictory or missing %s authority',async field=>{
    const f=fixture();
    if(field==='native') f.row.native.id='someone_else';
    if(field==='cwd') f.row.native.cwd='/foreign';
    if(field==='harness') f.row.native.harness='codex';
    if(field==='status') f.row.native.status='guessed';
    if(field==='hold') delete (f.row as any).human_stop;
    if(field==='ref') f.page.session_ref='session:foreign';
    await expect(f.reader.read('session:repair','details')).rejects.toThrow();
  });
  it('keeps authoritative HumanStop and rejects absent session instead of guessing idle',async()=>{
    const f=fixture();f.row.human_stop.held=true;
    expect(await f.reader.read('session:repair','details')).toMatchObject({humanStopHeld:true});
    await expect(f.reader.read('session:missing','progress')).rejects.toThrow();
  });
  it('changes progress fingerprint when an actual repair reply arrives',async()=>{
    const f=fixture();const before:any=await f.reader.read('session:repair','progress');
    f.page.page.messages[0]!.text='Completed independent verification';
    const after:any=await f.reader.read('session:repair','progress');
    expect(after.fingerprint).not.toBe(before.fingerprint);
  });
});


describe('one diagnostic turn readback',()=>{
  const receipt='ahap-receipt:v1:{"kind":"message","native_id":"msg_initial"}';
  function once(messages:unknown[], admission:unknown={operationId:'operation:once',inputId:'input:once',nativeReceiptId:receipt}) {
    const f=fixture();
    const call=async(name:string,args:Record<string,unknown>)=>name==='session_messages'?{session_ref:'session:repair',page:{messages:messages.map((m:any,index:number)=>({created:index+1,...m})),complete:false}}:f.call(name,args);
    return {f,reader:createNoticePlaceSessionRead({port:{call},instanceRef:'opencode-noticeplace-local',cwd:'/project',diagnosisAdmission:async()=>admission})};
  }
  it('does not present create-idle or an old assistant answer as completion',async()=>{
    const {reader}=once([{id:'old',role:'assistant',phase:'stop',text:'old response'}]);
    expect(await reader.read('session:repair','details')).toMatchObject({session:{status:'running'},messages:[]});
  });
  it('returns only the terminal answer following this exact native input',async()=>{
    const {reader}=once([{id:'old',role:'assistant',phase:'stop',text:'old response'},{id:'msg_initial',role:'user',text:'diagnose'},{id:'answer',role:'assistant',phase:'stop',text:'diagnostic outcome'}]);
    const value:any=await reader.read('session:repair','details');
    expect(value.session.status).toBe('idle');
    expect(value.messages.map((m:any)=>m.id)).toEqual(['msg_initial','answer']);
    expect(value.diagnosis).toMatchObject({inputId:'input:once',terminal:true});
  });
  it('keeps a streaming assistant busy even if the native session momentarily says idle',async()=>{
    const {reader}=once([{id:'msg_initial',role:'user',text:'diagnose'},{id:'answer',role:'assistant',phase:'streaming',text:'working'}]);
    expect(await reader.read('session:repair','progress')).toMatchObject({session:{status:'running'}});
  });
  it('returns durable operation and native identity on both observer views',async()=>{
    const {reader}=once([{id:'msg_initial',role:'user',text:'diagnose'},{id:'answer',role:'assistant',phase:'stop',text:'done'}]);
    for(const kind of ['progress','details'] as const) {
      expect(await reader.read('session:repair',kind)).toMatchObject({
        nativeSessionId:'ses_native',humanStopHeld:false,
        diagnosis:{operationId:'operation:once',inputId:'input:once',nativeReceiptId:receipt,terminal:true},
      });
    }
  });
  it('refuses an observer receipt without its original operation binding',async()=>{
    const {reader}=once([{id:'msg_initial',role:'user',text:'diagnose'}],{inputId:'input:once',nativeReceiptId:receipt});
    await expect(reader.read('session:repair','details')).rejects.toThrow('diagnosis_admission_unavailable');
  });
  it('rejects sessions without the admitted fresh create receipt',async()=>{
    const {reader}=once([],null);
    await expect(reader.read('session:repair','details')).rejects.toThrow('diagnosis_admission_unavailable');
  });
  it('fails closed if a later user turn supersedes the admitted diagnostic turn',async()=>{
    const {reader}=once([{id:'msg_initial',role:'user',text:'diagnose'},{id:'later',role:'user',text:'foreign follow-up'},{id:'answer',role:'assistant',phase:'stop',text:'wrong answer'}]);
    await expect(reader.read('session:repair','details')).rejects.toThrow('diagnosis_turn_superseded');
  });
});


it('normalizes current native newest-first pages around the exact initial input',async()=>{
  const f=fixture();
  const call=async(name:string,args:Record<string,unknown>)=>name==='session_messages'?{session_ref:'session:repair',page:{messages:[{id:'answer',role:'assistant',phase:'stop',text:'current answer',created:30},{id:'msg_initial',role:'user',text:'diagnose',created:20},{id:'old',role:'assistant',phase:'stop',text:'old',created:10}],complete:true,next_cursor:null}}:f.call(name,args);
  const reader=createNoticePlaceSessionRead({port:{call},instanceRef:'opencode-noticeplace-local',cwd:'/project',diagnosisAdmission:async()=>({operationId:'operation:once',inputId:'input',nativeReceiptId:'msg_initial'})});
  const result:any=await reader.read('session:repair','details');
  expect(result.session.status).toBe('idle');expect(result.messages.map((m:any)=>m.id)).toEqual(['msg_initial','answer']);
});
it('reads bounded older pages until the initial receipt is present, preserving exact session binding',async()=>{
  const f=fixture();
  const call=vi.fn(async(name:string,args:Record<string,unknown>)=>name==='session_messages'?{session_ref:'session:repair',page:args.cursor?{messages:[{id:'msg_initial',role:'user',created:10,text:'diagnose'}],complete:true,next_cursor:null}:{messages:[{id:'answer',role:'assistant',phase:'stop',created:20,text:'done'}],complete:false,next_cursor:'older'}}:f.call(name,args));
  const reader=createNoticePlaceSessionRead({port:{call},instanceRef:'opencode-noticeplace-local',cwd:'/project',diagnosisAdmission:async()=>({operationId:'operation:once',inputId:'input',nativeReceiptId:'msg_initial'})});
  expect(await reader.read('session:repair','details')).toMatchObject({session:{status:'idle'},diagnosis:{terminal:true}});
  expect(call).toHaveBeenCalledWith('session_messages',{session_ref:'session:repair',cursor:'older'});
});
