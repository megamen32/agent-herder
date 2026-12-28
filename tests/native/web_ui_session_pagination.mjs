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
   const rows=Array.from({length:firstSize===100?110:45},(_,i)=>({id:'chatgpt::pagination-'+i,harness,hostId,title:'Pagination fixture '+String(i).padStart(3,'0'),cwd:'/fixture',status:'idle',messageCount:1,meta:{}}));
   rows[1]={...rows[1],harness:'zai',id:'zai::pagination-1'};
   const reads=[],writes=[];let phase=0,failRefresh=false,holdPage,releasePage;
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
     const cursor=u.searchParams.get('cursor'),limit=Number(u.searchParams.get('limit')),search=u.searchParams.get('search');reads.push({cursor,limit,phase,search});
     if(failRefresh&&cursor)return r.fulfill({status:503,json:{error:'synthetic refresh failed'}});
     const ordered=search==='Filtered'? [{...rows[0],title:'Filtered new query'}] : (phase>=2?rows.slice(firstSize===100?2:1):rows).map((row,i)=>phase&&i===0?{...row,title:phase===1?'Updated first row':'Live changed first row',status:phase>=2?'running':row.status}:row);
     if(firstSize===100&&phase>=2&&!search)ordered.splice(1,0,{...rows[0],id:'chatgpt::created',title:'New live fixture chat'});
     const offset=Number(cursor||0),count=Math.min(limit,cursor?5:firstSize),page=ordered.slice(offset,offset+count),next=offset+page.length;
     if(phase===4&&cursor&&!search){holdPage?.();await new Promise(resolve=>releasePage=resolve);}
     return r.fulfill({json:{sessions:page,total:ordered.length,nextCursor:next<ordered.length?String(next):null,options:{hosts:[],cwds:[],projects:[],harnesses:[]},applied:{},warming:false}});
    }
    if(p.endsWith('/details')){const id=decodeURIComponent(p.split('/').at(-2));return r.fulfill({json:{session:rows.find(row=>row.id===id),messages:phase===2&&id===rows[firstSize+4].id?[{id:'detail-event',role:'user',parts:[{type:'text',text:'Selected detail event handled'}]}]:[],history:{complete:true}}});}
    return r.fulfill({json:{hosts:[],machines:[],sessions:[],jobs:[],items:[],choices:[],requests:[],projects:[],overview:[],adapters:[]}});
   });
   await pagination.goto(origin+'/');
   const older=pagination.locator('.session-row').filter({hasText:rows[firstSize+4].title});
   const moves=[];
   for(const {harness,title} of rows.slice(0,2)){
    const row=pagination.locator(`button.session-row[data-harness="${harness}"]`).filter({hasText:title});
    await row.waitFor();
    assert.ok(await row.isEnabled(),`${harness} row remains selectable`);
    const controls=row.locator('..');
    assert.equal(await controls.getByRole('button',{name:`Закрепить сессию: ${title}`,exact:true}).count(),1);
    if(await controls.locator('button').filter({hasText:'В проект'}).count())moves.push(harness);
   }
   assert.deepEqual(moves,[],'sidebar must omit unavailable project moves');
   phase=1;await pagination.evaluate(()=>window.emitPaginationEvent());
   await pagination.locator('.session-row').filter({hasText:'Updated first row'}).waitFor();
   assert.ok(reads.some(row=>row.phase===1&&row.cursor===null),'single-page event refresh still fetches current list');
   if(!await older.count())await pagination.getByRole('button',{name:/Догрузить ещё с сервера/}).click();
   await older.waitFor();await older.click();
   await pagination.locator('.chat-header').getByRole('heading',{name:rows[firstSize+4].title}).waitFor();
   const before=await pagination.locator('.session-row').count(),beforeReads=reads.length;phase=2;
   await pagination.evaluate(()=>window.emitPaginationEvent());
   await pagination.getByText('Selected detail event handled',{exact:true}).waitFor();
   const live=pagination.locator('.session-row').filter({hasText:'Live changed first row'});await live.waitFor({timeout:2500});assert.equal(await live.getAttribute('data-status'),'running');
   if(firstSize===100)await pagination.locator('.session-row').filter({hasText:'New live fixture chat'}).waitFor();
   const after={count:await pagination.locator('.session-row').count(),older:await older.count(),selected:await older.evaluateAll(nodes=>nodes.some(node=>node.classList.contains('selected'))),writes};
   const refreshReads=reads.slice(beforeReads);
   console.log('live pagination event fixture',JSON.stringify({before,after,refreshReads}));
   assert.deepEqual({before,after},{before:firstSize+5,after:{count:firstSize===100?105:44,older:1,selected:true,writes:[]}},'fresh live window preserves loaded count or true terminal total');
   assert.deepEqual(refreshReads.map(row=>[row.cursor,row.limit]),firstSize===100?[[null,105],['100',5]]:[[null,100],['40',60]],'fresh first page uses current row count and follows numeric byte-capped pages');
   if(firstSize===100){
    const skipped=pagination.locator('.session-row').filter({hasText:rows[105].title});await skipped.waitFor();
    await pagination.getByRole('button',{name:/Догрузить ещё с сервера/}).click();
    await pagination.locator('.session-row').filter({hasText:rows[109].title}).waitFor();
    assert.equal(reads.at(-1).cursor,'105','append uses refreshed cursor');
   }
   phase=3;failRefresh=true;
   const beforeFailure=await pagination.locator('.session-row').count();
   const failedFallback=pagination.waitForResponse(res=>new URL(res.url()).pathname==='/api/sessions'&&res.status()===503);
   await pagination.evaluate(()=>window.emitPaginationEvent());await failedFallback;
   await pagination.getByRole('alert').filter({hasText:'Не удалось обновить список чатов.'}).waitFor();
   assert.equal(await pagination.locator('.session-row').count(),beforeFailure,'failed follow-up page cannot replace prior window');
   assert.ok(await older.count());failRefresh=false;
   if(firstSize===100){
    phase=4;const held=new Promise(resolve=>holdPage=resolve);
    await pagination.evaluate(()=>window.emitPaginationEvent());await held;
    await pagination.getByRole('button',{name:/Фильтры/}).click();
    await pagination.locator('.session-settings').getByRole('textbox',{name:'Поиск'}).fill('Filtered');
    await pagination.locator('.session-row').filter({hasText:'Filtered new query'}).waitFor();
    const summaryButtons=await pagination.locator('.chat-filter-summary button').evaluateAll(buttons=>buttons.map(button=>{
      const style=getComputedStyle(button), rect=button.getBoundingClientRect();
      const lineHeight=style.lineHeight==='normal'?parseFloat(style.fontSize)*1.2:parseFloat(style.lineHeight);
      return {height:rect.height,lineHeight};
    }));
    assert.ok(summaryButtons.every(({height})=>height<=32),`filter summary buttons wrapped: ${JSON.stringify(summaryButtons)}`);
    releasePage();await pagination.waitForTimeout(100);
    assert.equal(await pagination.locator('.session-row').count(),1,'late old-query page never publishes');
    assert.equal(await pagination.locator('.session-row').filter({hasText:'Filtered new query'}).count(),1);
   }
   assert.deepEqual(writes,[]);
   console.log('live pagination failure and query fixture',JSON.stringify({firstSize,beforeFailure,reads}));
  } finally {await pagination.close();}
  }
 } finally {await browser.close();}
})().catch(e=>{console.error(e.message);process.exitCode=1;});
