import {describe,it,expect} from 'vitest';
import {SessionViewCache,cacheRemovals,defaultViewCacheSettings,readViewCacheSettings,type CacheRow,type ViewCacheSettings,type ViewCacheStore} from '../src/web-ui/fleet/view-cache.js';
function fixture(){let time=1000;let settings:ViewCacheSettings={...defaultViewCacheSettings};const rows=new Map<string,CacheRow>();const store:ViewCacheStore={read:async k=>rows.get(k),commit:async(r,settings,now)=>{const meta=[...rows.values()].filter(row=>row.key!==r?.key);if(r)meta.unshift(r);const remove=cacheRemovals(meta,settings,now);for(const k of remove)rows.delete(k);if(r&&!remove.includes(r.key))rows.set(r.key,r);},clear:async()=>{rows.clear();}};const cache=new SessionViewCache(store,()=>settings,()=>time);const otherCache=new SessionViewCache(store,()=>settings,()=>time);cache.authorize('owner');otherCache.authorize('owner');return {cache,otherCache,rows,advance:(n:number)=>{time+=n;},settings:(s:ViewCacheSettings)=>{settings=s;}};}
const address={hostId:'44',harness:'codex',nativeSessionId:'same'};
describe('recent read-view cache (fast unit; expected 1s, max 10s)',()=>{
 it('defaults to a day; expires by live-read time, not by repeat opens',async()=>{const f=fixture();await f.cache.put('owner',address,{text:'hello'});f.advance(23*3600000);expect((await f.cache.get<any>('owner',address))?.value.text).toBe('hello');f.advance(3600000);expect(await f.cache.get('owner',address)).toBeUndefined();expect(f.rows.size).toBe(0);});
 it('separates profile, host, harness and exact native ID, survives new cache instance',async()=>{const f=fixture();await f.cache.put('owner',address,{text:'private'});for(const [scope,a]of [['other',address],['owner',{...address,hostId:'88'}],['owner',{...address,harness:'zcode'}],['owner',{...address,nativeSessionId:'different'}]] as const)expect(await f.cache.get(scope,a)).toBeUndefined();expect((await f.cache.get<any>('owner',address))?.value.text).toBe('private');});
 it('never caches a full oversized transcript; bounds count and clears disabled retention',async()=>{const f=fixture();await f.cache.put('owner',address,{text:'a'.repeat(1024*1024)});expect(f.rows.size).toBe(0);for(let i=0;i<140;i++){f.advance(1);await f.cache.put('owner',{...address,nativeSessionId:String(i)},{text:'hello'});}expect(f.rows.size).toBe(128);f.settings({hours:0,maxMiB:16});await f.cache.prune();expect(f.rows.size).toBe(0);});
 it('evicts oldest views at byte cap instead of retaining every session',async()=>{const f=fixture();f.settings({hours:24,maxMiB:16});for(let i=0;i<20;i++){f.advance(1);await f.cache.put('owner',{...address,nativeSessionId:String(i)},{text:'a'.repeat(900000)});}expect([...f.rows.values()].reduce((n,r)=>n+r.bytes,0)).toBeLessThanOrEqual(16*1024*1024);expect(await f.cache.get('owner',{...address,nativeSessionId:'0'})).toBeUndefined();});
 it('fails open for read performance when browser storage is unavailable, never fetches/sends',async()=>{const fail=async()=>{throw new Error('quota');};const c=new SessionViewCache({read:fail,commit:fail,clear:fail},()=>defaultViewCacheSettings);expect(await c.get('u',address)).toBeUndefined();await expect(c.put('u',address,{})).resolves.toBeUndefined();});
 it('rejects broken settings and does not admit arbitrary size or duration',()=>{expect(readViewCacheSettings({getItem:()=>'{"hours":999,"maxMiB":999}'})).toEqual(defaultViewCacheSettings);expect(readViewCacheSettings({getItem:()=>'{"hours":72,"maxMiB":16}'})).toEqual({hours:72,maxMiB:16});});
});
it('accounts concurrent tab writes inside the store transaction, preserving the shared byte cap',async()=>{const f=fixture();f.settings({hours:24,maxMiB:16});await Promise.all(Array.from({length:20},(_,i)=>(i%2?f.cache:f.otherCache).put('owner',{...address,nativeSessionId:String(i)},{text:'x'.repeat(900000)})));expect([...f.rows.values()].reduce((n,r)=>n+r.bytes,0)).toBeLessThanOrEqual(16*1024*1024);});

it('retains exact hydrated history while merging ordered latest ids and rejects a foreign view', async()=>{
 const {mergeLocalDetailTail}=await import('../src/web-ui/session-metadata.js');
 const session={id:'same',hostId:'44',harness:'codex',title:'fixture',cwd:'/fixture',status:'idle'} as const;
 const msg=(id:string,text=id)=>({id,role:'user' as const,parts:[{type:'text' as const,text}]});
 const old={session,messages:Array.from({length:20},(_,i)=>msg(String(i+1)))};
 const tail={session,messages:[msg('19','updated'),msg('20'),msg('21')]};
 const merged=mergeLocalDetailTail(old,tail);
 expect(merged.messages.map(m=>m.id)).toEqual(Array.from({length:21},(_,i)=>String(i+1)));
 expect(merged.messages[18]).toEqual(msg('19','updated'));
 expect(old.messages[18]).toEqual(msg('19'));
 for(const foreign of [{...session,hostId:'88'},{...session,id:'other'},{...session,harness:'chatgpt'}]) {
  expect(mergeLocalDetailTail({...old,session:foreign},tail)).toEqual(tail);
 }
 expect(mergeLocalDetailTail({...old,messages:Array.from({length:50},(_,i)=>msg(String(i+1)))},{...tail,messages:[msg('50'),msg('51')]}).messages.map(m=>m.id)).toEqual(Array.from({length:50},(_,i)=>String(i+2)));
});

it('evicts the least recently opened view, not the oldest saved copy', async()=>{
 const f=fixture();
 await f.cache.put('owner',address,{text:'keep'});
 for(let i=0;i<127;i++){f.advance(1);await f.cache.put('owner',{...address,nativeSessionId:String(i)},{text:'other'});}
 f.advance(1);
 expect((await f.cache.get('owner',address))?.savedAt).toBe(1000);
 f.advance(1);
 await f.cache.put('owner',{...address,nativeSessionId:'new'},{text:'new'});
 expect((await f.cache.get('owner',address))?.value).toEqual({text:'keep'});
 expect(await f.cache.get('owner',{...address,nativeSessionId:'0'})).toBeUndefined();
});

it('does not expose a stored copy before cache identity authorization',async()=>{const f=fixture();f.rows.set(JSON.stringify(['owner','44','codex','same']),{key:JSON.stringify(['owner','44','codex','same']),scope:'owner',savedAt:1000,accessedAt:1000,bytes:18,json:'{"text":"private"}'});const pending=new SessionViewCache({read:async k=>f.rows.get(k),commit:async()=>{},clear:async()=>{}},()=>defaultViewCacheSettings,()=>1000);expect(await pending.get('owner',address)).toBeUndefined();pending.authorize('owner');expect((await pending.get<any>('owner',address))?.value.text).toBe('private');});

it('reports whether pruning another account completed, including a retry after a transient failure', async()=>{
 let attempts=0;
 const cache=new SessionViewCache({
  read:async()=>undefined,commit:async()=>{},clear:async()=>{},
  retain:async()=>{if(++attempts===1)throw new Error('transaction aborted');},
 },()=>defaultViewCacheSettings);
 expect(await cache.retain('owner')).toBeUndefined();
 expect(await cache.retain('owner')).toBe(true);
 expect(attempts).toBe(2);
});
