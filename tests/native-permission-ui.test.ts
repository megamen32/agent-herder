import {expect,it,vi} from 'vitest';
import {createElement} from 'react';
import {renderToStaticMarkup} from 'react-dom/server';
import {createNativePermissionApproval,nativePermissionActionability,nativePermissionRequestId,nativePermissionProgress,decodeReadonlyPermissionMode,ReadonlyPermissionModeFacts} from '../src/web-ui/native-permission.js';
const target={hostId:'host-a',harness:'zcode',sessionId:'native/id',requestId:'permission/id',detailHash:'a'.repeat(64)};

it('requires an exact fresh native request that the harness says is answerable',()=>{
 const state={target:{hostId:'host-a',harness:'zcode',sessionId:target.sessionId},permissionId:target.requestId,state:'actionable',detailHash:target.detailHash,detail:{toolName:'Fixture tool',command:'printf fixture'}};
 expect(nativePermissionActionability(state,target)).toBe('actionable');
 expect(nativePermissionActionability({...state,detail:undefined},target)).toBe('unavailable');
 expect(nativePermissionActionability({...state,detail:{toolName:'',reason:'  '}},target)).toBe('unavailable');
 expect(nativePermissionActionability({...state,detail:{command:'x'.repeat(8193)}},target)).toBe('unavailable');
 expect(nativePermissionActionability({...state,detail:{command:'a, b',resources:['a','b']}},target)).toBe('actionable');
 expect(nativePermissionActionability({...state,detail:{command:'a, b',resources:['a',7]}},target)).toBe('unavailable');
 expect(nativePermissionActionability({...state,detail:{resources:Array(65).fill('a')}},target)).toBe('unavailable');
 expect(nativePermissionActionability({...state,state:'unsupported'},target)).toBe('unsupported');
 expect(nativePermissionActionability({...state,target:{...state.target,hostId:'host-b'}},target)).toBe('stale');
 expect(nativePermissionActionability({...state,permissionId:'different-request'},target)).toBe('stale');
 expect(nativePermissionActionability({...state,state:'unknown'},target)).toBe('unavailable');
 expect(nativePermissionActionability(null,target)).toBe('unavailable');
});

it('answers the captured exact request once, without granting persistent rights',async()=>{
 const fetcher=vi.fn(async()=>new Response(JSON.stringify({ok:true,target:{hostId:target.hostId,harness:target.harness,sessionId:target.sessionId},permissionId:target.requestId,state:'request_gone',response:'allow',detailHash:target.detailHash}),{status:200}));
 const approve=createNativePermissionApproval(fetcher as typeof fetch);
 const [first,second]=await Promise.all([approve(target),approve(target)]);
 expect(first.state).toBe('sent');expect(second.state).toBe('sent');
 expect(fetcher).toHaveBeenCalledTimes(1);
 expect(fetcher).toHaveBeenCalledWith('/api/sessions/zcode/native%2Fid/permissions/permission%2Fid',expect.objectContaining({method:'POST',body:JSON.stringify({hostId:'host-a',response:'allow',remember:false,detailHash:target.detailHash})}));
});

it('does not replay a lost reply, including after the UI is remounted',async()=>{
 const values=new Map<string,string>(),storage={getItem:(key:string)=>values.get(key)??null,setItem:(key:string,value:string)=>{values.set(key,value);}};
 const fetcher=vi.fn(async()=>{throw Error('reply lost');});
 expect((await createNativePermissionApproval(fetcher as typeof fetch,storage)(target)).state).toBe('unknown');
 expect((await createNativePermissionApproval(fetcher as typeof fetch,storage)(target)).state).toBe('unknown');
 expect(fetcher).toHaveBeenCalledTimes(1);
 await createNativePermissionApproval(fetcher as typeof fetch,storage)({...target,requestId:'a-new-request'});
 expect(fetcher).toHaveBeenCalledTimes(2);
});

it('can send one exact denial and will not admit the opposite answer afterwards',async()=>{
 const fetcher=vi.fn(async()=>new Response(JSON.stringify({ok:true,target:{hostId:target.hostId,harness:target.harness,sessionId:target.sessionId},permissionId:target.requestId,state:'request_gone',response:'deny',detailHash:target.detailHash}),{status:200}));
 const approve=createNativePermissionApproval(fetcher as typeof fetch);
 expect((await approve(target,'deny')).state).toBe('sent');
 expect(fetcher).toHaveBeenCalledTimes(1);
 expect(fetcher).toHaveBeenCalledWith('/api/sessions/zcode/native%2Fid/permissions/permission%2Fid',expect.objectContaining({body:JSON.stringify({hostId:'host-a',response:'deny',remember:false,detailHash:target.detailHash})}));
 expect((await approve(target,'allow')).response).toBe('deny');
 expect(fetcher).toHaveBeenCalledTimes(1);
});

it('blocks a replay when a legacy attempt is not bound to a host',async()=>{
 const fetcher=vi.fn(async()=>new Response(JSON.stringify({ok:true}),{status:200}));
 const oldKey='agent-herder.permission.'+JSON.stringify(['zcode','native/id','permission/id']);
 const values=new Map([[oldKey,'sent:deny']]);
 const storage={getItem:(key:string)=>values.get(key)??null,setItem:(key:string,value:string)=>values.set(key,value)};
 const result=await createNativePermissionApproval(fetcher as typeof fetch,storage)(target);
 expect(result.state).toBe('unknown');
 expect(fetcher).not.toHaveBeenCalled();
});

it('reads the exact mode and pending count without enabling any permission mutation',()=>{
 const exact={hostId:'host-a',harness:'zcode' as const,sessionId:target.sessionId};
 const state={target:exact,scope:'session',currentMode:'yolo',canSetMode:false,pendingCount:2,observedAt:'2026-12-25T00:00:00Z'};
 const decoded=decodeReadonlyPermissionMode({available:true,permissionState:state},exact);
 expect(decoded).toMatchObject({available:true,permissionState:{currentMode:'yolo',pendingCount:2,canSetMode:false,pendingRequests:[],supportedModes:[]}});
 const markup=renderToStaticMarkup(createElement(ReadonlyPermissionModeFacts,{state:decoded.permissionState!}));
 expect(markup).toContain('<strong>yolo</strong>');
 expect(markup).toContain('<strong>2</strong>');
 expect(markup).not.toMatch(/<button|<select|private-id/);
 expect(nativePermissionActionability(state,target)).toBe('unsupported');
 expect(nativePermissionActionability({...state,pendingRequests:[{id:target.requestId,canRespond:true}]},target)).toBe('unavailable');
 for(const invalid of [{...state,canSetMode:true},{...state,pendingCount:'2'},{...state,target:{...exact,hostId:'foreign'}},{...state,pendingRequests:[{id:target.requestId,canRespond:true}]},{...state,observedAt:'invalid'}]){
  expect(decodeReadonlyPermissionMode({available:true,permissionState:invalid},exact).available).toBe(false);
 }
 expect(decodeReadonlyPermissionMode({available:false,reason:'unsupported'},exact)).toEqual({available:false,reason:'unsupported'});
});

it('never calls a bare transport acknowledgement or a foreign receipt sent',async()=>{
 for(const body of [{ok:true},{ok:true,target:{hostId:'other',harness:target.harness,sessionId:target.sessionId},permissionId:target.requestId,state:'request_gone',response:'allow',detailHash:target.detailHash}]){
  const fetcher=vi.fn(async()=>new Response(JSON.stringify(body),{status:200}));
  expect((await createNativePermissionApproval(fetcher as typeof fetch)(target)).state).toBe('unknown');
 }
});

it('selects an ID only from an exact selected-session actionable receipt',()=>{
 const exact={hostId:'host-a',harness:'opencode',sessionId:'native'};
 const state={target:exact,permissionId:'native-pending',state:'actionable',detailHash:'a'.repeat(64),detail:{toolName:'Fixture tool',command:'printf fixture'}};
 expect(nativePermissionRequestId(state,exact)).toBe('native-pending');
 expect(nativePermissionRequestId({...state,target:{...exact,hostId:'foreign'}},exact)).toBeUndefined();
 expect(nativePermissionRequestId({...state,state:'unknown'},exact)).toBeUndefined();
 expect(nativePermissionRequestId({...state,permissionId:'../x'},exact)).toBeUndefined();
 expect(nativePermissionRequestId({...state,permissionId:''},exact)).toBeUndefined();
});

it('only exact preclaim detail_changed releases the local click fence for fresh explicit approval',async()=>{
 const response=(hash:string)=>({ok:false,state:'detail_changed',nonRetryable:false,target:{hostId:target.hostId,harness:target.harness,sessionId:target.sessionId},permissionId:target.requestId,response:'allow',detailHash:hash});
 const values=new Map<string,string>(),storage={getItem:(key:string)=>values.get(key)??null,setItem:(key:string,value:string)=>{values.set(key,value);}};
 const fetcher=vi.fn(async()=>new Response(JSON.stringify(response(target.detailHash)),{status:200}));
 const approve=createNativePermissionApproval(fetcher as typeof fetch,storage);
 expect((await approve(target)).state).toBe('not_attempted');
 expect((await approve({...target,detailHash:'b'.repeat(64)})).state).toBe('unknown');
 expect(fetcher).toHaveBeenCalledTimes(2);
 await approve({...target,detailHash:'c'.repeat(64)});
 expect(fetcher).toHaveBeenCalledTimes(2);
});

it('decodes honest exact ordered pending totals without inheriting a foreign or malformed ordinal',()=>{
 const exact={hostId:'h',harness:'opencode',sessionId:'s'};
 const action={target:exact,state:'actionable',permissionId:'a',detailHash:'a'.repeat(64),detail:{toolName:'Fixture'},position:2,pendingCount:3};
 expect(nativePermissionProgress(action,exact)).toEqual({position:2,pendingCount:3});
 expect(nativePermissionRequestId(action,exact)).toBe('a');
 expect(nativePermissionActionability(action,{...exact,requestId:'a'})).toBe('actionable');
 for(const bad of [{...action,position:4},{...action,pendingCount:-1},{...action,pendingCount:'3'},{...action,position:undefined},{...action,target:{...exact,hostId:'other'}}]){
  expect(nativePermissionProgress(bad,exact)).toBeUndefined();
  expect(nativePermissionRequestId(bad,exact)).toBeUndefined();
 }
 expect(nativePermissionProgress({target:exact,state:'unsupported',permissionId:'',pendingCount:1},exact)).toEqual({pendingCount:1});
 expect(nativePermissionProgress({target:exact,state:'stale',permissionId:'',pendingCount:0},exact)).toEqual({pendingCount:0});
 expect(nativePermissionProgress({target:exact,state:'unknown',permissionId:''},exact)).toBeUndefined();
});
