// Browser smoke for the built web UI; it uses only local assets and mocked APIs.
// Run from the repository root after building web-static. As for the native
// browser fixture, PLAYWRIGHT_MODULE can be an absolute playwright-core index.mjs.
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || 'playwright-core');
const origin = 'http://bezharness-fixture.test';
(async()=>{
 const browser=await chromium.launch({executablePath:process.env.HERDER_FIXTURE_CHROMIUM});
 try {
  for(const firstSize of [100,40]){
  const pagination=await browser.newPage({viewport:{width:1440,height:800}});
  try {
   const hostId='pagination-fixture',harness='chatgpt',scope='pagination-fixture-scope';
   const rows=Array.from({length:firstSize+10},(_,i)=>({id:'chatgpt::pagination-'+i,harness,hostId,title:'Pagination fixture '+String(i).padStart(3,'0'),cwd:'/fixture',status:'idle',messageCount:1,meta:{}}));
   const reads=[],writes=[];let phase=0,failRefresh=false;
   await pagination.addInitScript(()=>{
    const streams=new Set();
    window.EventSource=class {constructor(){streams.add(this);}close(){streams.delete(this);}};
    window.emitPaginationEvent=()=>{for(const stream of streams)stream.onmessage?.({data:JSON.stringify({uri:'herder://sessions/new-fixture',action:'created'})});};
   });
   await pagination.route('**/*',async r=>{
    const u=new URL(r.request().url()),p=u.pathname,method=r.request().method(),assets=path.resolve(process.env.BUILD_DIR||'dist/web-static');
    if(u.origin!==origin)return r.abort();
    if(p==='/')return r.fulfill({contentType:'text/html',body:await fs.readFile(path.join(assets,'index.html'))});
    if(p.startsWith('/assets/'))return r.fulfill({path:path.join(assets,p)});
    if(method!=='GET'){writes.push([method,p]);return r.abort();}
    if(p==='/api/fleet/hosts')return r.fulfill({json:{hosts:[],complete:true,defaultHostId:hostId,scopeKey:scope}});
    if(p==='/api/fleet/inventory')return r.fulfill({json:{hosts:[],pages:[],scopeKey:scope}});
    if(p==='/api/fleet/chats'||p==='/api/sessions'){
     const cursor=u.searchParams.get('cursor');reads.push({cursor,phase});
     if(failRefresh&&!cursor)return r.fulfill({status:503,json:{error:"synthetic refresh failed"}});
     const ordered=phase>=2?rows.slice(1):rows;
     const offset=cursor==='page-2'?firstSize:cursor==='page-3'?firstSize+5:0;
     const first=ordered.slice(0,firstSize).map((row,i)=>phase&&i===0?{...row,title:phase===1?'Updated first row':'Unexpected paginated replacement'}:row);
     return r.fulfill({json:{sessions:cursor?ordered.slice(offset,offset+5):first,total:ordered.length,nextCursor:cursor==='page-3'?null:cursor?'page-3':'page-2',options:{hosts:[],cwds:[],projects:[],harnesses:[]},applied:{},warming:false}});
    }
    if(p.endsWith('/details')){const id=decodeURIComponent(p.split('/').at(-2));return r.fulfill({json:{session:rows.find(row=>row.id===id),messages:phase===2&&id===rows[firstSize+4].id?[{id:'detail-event',role:'user',parts:[{type:'text',text:'Selected detail event handled'}]}]:[],history:{complete:true}}});}
    return r.fulfill({json:{hosts:[],machines:[],sessions:[],jobs:[],items:[],choices:[],requests:[],projects:[],overview:[],adapters:[]}});
   });
   await pagination.goto(origin+'/');
   const older=pagination.locator('.session-row').filter({hasText:rows[firstSize+4].title});
   await pagination.locator('.session-row').filter({hasText:'Pagination fixture 000'}).waitFor();
   phase=1;await pagination.evaluate(()=>window.emitPaginationEvent());
   await pagination.locator('.session-row').filter({hasText:'Updated first row'}).waitFor();
   assert.ok(reads.some(row=>row.phase===1&&row.cursor===null),'single-page event refresh still fetches current list');
   await pagination.getByRole('button',{name:/Догрузить ещё с сервера/}).click();
   await older.waitFor();
   await older.click();
   await pagination.locator('.chat-header').getByRole('heading',{name:rows[firstSize+4].title}).waitFor();
   const before=await pagination.locator('.session-row').count();
   const beforeReads=reads.length;phase=2;
   const attemptedList= pagination.waitForResponse(res=>new URL(res.url()).pathname==='/api/fleet/chats',{timeout:700}).then(()=>true,()=>false);
   await pagination.evaluate(()=>window.emitPaginationEvent());
   await pagination.getByText('Selected detail event handled',{exact:true}).waitFor();
   const listRefreshed=await attemptedList;
   const after={count:await pagination.locator('.session-row').count(),older:await older.count(),selected:await older.evaluateAll(nodes=>nodes.some(node=>node.classList.contains('selected'))),listReads:reads.length-beforeReads,listRefreshed,writes};
   console.log('pagination event fixture',JSON.stringify({before,after,reads}));
   assert.deepEqual({before,after},{before:firstSize+5,after:{count:firstSize+5,older:1,selected:true,listReads:0,listRefreshed:false,writes:[]}},'existing appended rows and selected older chat survive a session event');
   const refresh=pagination.getByRole('button',{name:'Обновить список чатов'});
   if(!await refresh.count()){
    await pagination.getByRole('button',{name:/Догрузить ещё с сервера/}).click();
    await pagination.locator('.session-row').filter({hasText:rows[firstSize+6].title}).waitFor();
    const missing=await pagination.locator('.session-row').filter({hasText:rows[firstSize+5].title}).count();
    console.log('stale offset skips row',JSON.stringify({firstSize,missing,reads:reads.slice(beforeReads)}));
    assert.equal(missing,1,'stale offset skipped a still-reachable row');
   }
   await refresh.waitFor({timeout:2000});
   assert.equal(await pagination.getByRole('button',{name:/Догрузить ещё с сервера/}).count(),0,'stale offset cannot be used');
   failRefresh=true;
   const failedFallback=pagination.waitForResponse(res=>new URL(res.url()).pathname==='/api/sessions'&&res.status()===503);
   await refresh.click();await failedFallback;
   await pagination.waitForTimeout(100);
   assert.equal(await refresh.count(),1,'failed explicit refresh keeps stale cursor action');
   assert.equal(await older.count(),1);
   failRefresh=false;
   await refresh.click();
   await pagination.getByRole('button',{name:/Догрузить ещё с сервера/}).waitFor();
   await pagination.getByRole('button',{name:/Догрузить ещё с сервера/}).click();
   const skipped=pagination.locator('.session-row').filter({hasText:rows[firstSize+5].title});
   await skipped.waitFor();
   assert.deepEqual(reads.slice(beforeReads).map(row=>row.cursor),[null,null,null,'page-2'],'explicit reload uses fresh first page before next offset');
   assert.deepEqual(writes,[]);
   console.log('stale cursor refresh fixture',JSON.stringify({firstSize,reached:rows[firstSize+5].title,reads:reads.slice(beforeReads)}));
  } finally {await pagination.close();}
  }
 } finally {await browser.close();}
})().catch(e=>{console.error(e.message);process.exitCode=1;});
