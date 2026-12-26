// Fast unit: slow native history must survive a stream of refresh events.
// Expected .1s, emergency 2s per case.
import {expect,it} from 'vitest';
import {DetailsReadGate,canAdoptLocalDetailScope,type SessionDetails} from '../src/web-ui/session-metadata.js';
it('accepts the pending history after repeated background refreshes',async()=>{
 const gate=new DetailsReadGate();
 const first=gate.begin('zcode:original',true)!;
 let release!:()=>void;const response=new Promise<void>(r=>release=r);
 let shown=false;const read=response.then(()=>{shown=gate.isCurrent(first);gate.finish(first);});
 for(let i=0;i<100;i++)expect(gate.begin('zcode:original',false)).toBeUndefined();
 release();await read;expect(shown).toBe(true);
 const next=gate.begin('zcode:original',false)!;expect(next).toBeDefined();
 expect(gate.isCurrent(first)).toBe(false);expect(gate.isCurrent(next)).toBe(true);
});
it('does not apply an old session or clear a newer pending read',()=>{
 const gate=new DetailsReadGate(),old=gate.begin('zcode:old',true)!,current=gate.begin('zcode:new',true)!;
 gate.finish(old);expect(gate.isCurrent(old)).toBe(false);expect(gate.isCurrent(current)).toBe(true);
 expect(gate.begin('zcode:new',false)).toBeUndefined();
 gate.invalidate();expect(gate.isCurrent(current)).toBe(false);expect(gate.begin('zcode:new',false)).toBeDefined();
});
it('lets an explicit reload supersede a pending read of the same session',()=>{
 const gate=new DetailsReadGate(),old=gate.begin('zcode:one',true)!,current=gate.begin('zcode:one',true)!;
 expect(gate.isCurrent(old)).toBe(false);expect(gate.isCurrent(current)).toBe(true);
});
it('asks for one more read when an event arrived during the pending one',()=>{
 const gate=new DetailsReadGate(),first=gate.begin('zcode:one',true)!;
 gate.begin('zcode:one',false);gate.begin('zcode:one',false);
 expect(gate.finish(first)).toBe(true);
 const next=gate.begin('zcode:one',false)!;expect(gate.finish(next)).toBe(false);
});
it('does not repeat a read for a timer poll, another session, or a newer explicit read',()=>{
 const gate=new DetailsReadGate(),polled=gate.begin('chatgpt:one',true)!;
 gate.begin('chatgpt:one',false,true);expect(gate.finish(polled)).toBe(false);
 const old=gate.begin('zcode:old',true)!;gate.begin('zcode:old',false);
 const current=gate.begin('zcode:new',true)!;
 expect(gate.finish(old)).toBe(false);expect(gate.finish(current)).toBe(false);
 const left=gate.begin('zcode:new',true)!;gate.begin('zcode:new',false);gate.invalidate();
 expect(gate.finish(left)).toBe(false);
});

it('adopts a first known scope only for the current exact local read and consumes the skip once',()=>{
 const gate=new DetailsReadGate(),request=gate.begin('opencode:one',true)!;
 const scopes:string[]=[];gate.onInitialScope(request,scope=>scopes.push(scope));
 expect(gate.adoptInitialScope('scope-1','opencode:one',3,true)).toBe(true);
 expect(scopes).toEqual(['scope-1']);
 expect(gate.isCurrent(request)).toBe(true);
 expect(gate.consumeScopeAdoption('opencode:one',3)).toBe(true);
 expect(gate.consumeScopeAdoption('opencode:one',3)).toBe(false);
 expect(gate.adoptInitialScope('scope-2','opencode:one',3,true)).toBe(false);
 expect(scopes).toEqual(['scope-1']);
 const other=new DetailsReadGate();
 expect(other.adoptInitialScope('scope-1','opencode:one',3,false)).toBe(false);
 expect(other.adoptInitialScope('scope-2','opencode:one',3,true)).toBe(false);
 const changed=new DetailsReadGate();
 expect(changed.adoptInitialScope('scope-1','opencode:one',3,true)).toBe(true);
 expect(changed.consumeScopeAdoption('opencode:one',4)).toBe(false);
 expect(changed.consumeScopeAdoption('opencode:one',3)).toBe(false);
});

it('requires exact live local host, key, pin and previous host before initial adoption',()=>{
 const session={id:'one',harness:'opencode',hostId:'local'} as SessionDetails['session'],details={session,messages:[]};
 const key='opencode:one',pin={key,hostId:'local'};
 expect(canAdoptLocalDetailScope(details,key,'local','',pin,true)).toBe(true);
 expect(canAdoptLocalDetailScope(details,key,'','',pin,true)).toBe(false);
 expect(canAdoptLocalDetailScope(details,key,'other','',pin,true)).toBe(false);
 expect(canAdoptLocalDetailScope(details,key,'local','other',pin,true)).toBe(false);
 expect(canAdoptLocalDetailScope(details,key,'local','',pin,false)).toBe(false);
 expect(canAdoptLocalDetailScope(details,'opencode:other','local','',pin,true)).toBe(false);
 expect(canAdoptLocalDetailScope({...details,session:{...session,remote:true}},key,'local','',pin,true)).toBe(false);
});
