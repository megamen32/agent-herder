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
  const pagination=await browser.newPage({viewport:{width:1440,height:800}});
  try {
   const hostId='pagination-fixture',harness='chatgpt',scope='pagination-fixture-scope';
   const rows=Array.from({length:105},(_,i)=>({id:'chatgpt::pagination-'+i,harness,hostId,title:'Pagination fixture '+String(i).padStart(3,'0'),cwd:'/fixture',status:'idle',messageCount:1,meta:{}}));
   const reads=[],writes=[];let phase=0;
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
     const first=rows.slice(0,100).map((row,i)=>phase&&i===0?{...row,title:phase===1?'Updated first row':'Unexpected paginated replacement'}:row);
     return r.fulfill({json:{sessions:cursor?rows.slice(100):first,total:105,nextCursor:cursor?null:'page-2',options:{hosts:[],cwds:[],projects:[],harnesses:[]},applied:{},warming:false}});
    }
    if(p.endsWith('/details')){const id=decodeURIComponent(p.split('/').at(-2));return r.fulfill({json:{session:rows.find(row=>row.id===id),messages:phase===2&&id===rows[104].id?[{id:'detail-event',role:'user',parts:[{type:'text',text:'Selected detail event handled'}]}]:[],history:{complete:true}}});}
    return r.fulfill({json:{hosts:[],machines:[],sessions:[],jobs:[],items:[],choices:[],requests:[],projects:[],overview:[],adapters:[]}});
   });
   await pagination.goto(origin+'/');
   const older=pagination.locator('.session-row').filter({hasText:'Pagination fixture 104'});
   await pagination.locator('.session-row').filter({hasText:'Pagination fixture 000'}).waitFor();
   phase=1;await pagination.evaluate(()=>window.emitPaginationEvent());
   await pagination.locator('.session-row').filter({hasText:'Updated first row'}).waitFor();
   assert.ok(reads.some(row=>row.phase===1&&row.cursor===null),'single-page event refresh still fetches current list');
   await pagination.getByRole('button',{name:/Догрузить ещё с сервера/}).click();
   await older.waitFor();
   await older.click();
   await pagination.locator('.chat-header').getByRole('heading',{name:'Pagination fixture 104'}).waitFor();
   const before=await pagination.locator('.session-row').count();
   const beforeReads=reads.length;phase=2;
   const attemptedList= pagination.waitForResponse(res=>new URL(res.url()).pathname==='/api/fleet/chats',{timeout:700}).then(()=>true,()=>false);
   await pagination.evaluate(()=>window.emitPaginationEvent());
   await pagination.getByText('Selected detail event handled',{exact:true}).waitFor();
   const listRefreshed=await attemptedList;
   const after={count:await pagination.locator('.session-row').count(),older:await older.count(),selected:await older.evaluateAll(nodes=>nodes.some(node=>node.classList.contains('selected'))),listReads:reads.length-beforeReads,listRefreshed,writes};
   console.log('pagination event fixture',JSON.stringify({before,after,reads}));
   assert.deepEqual({before,after},{before:105,after:{count:105,older:1,selected:true,listReads:0,listRefreshed:false,writes:[]}},'existing appended rows and selected older chat survive a session event');
  } finally {await pagination.close();}
  const failures=[];
  for(const width of [1440,1024,390,314]){
   const page=await browser.newPage({viewport:{width,height:800}});
   await page.route('**/*',async r=>{
    const url=new URL(r.request().url()), p=url.pathname;
    if(url.origin!==origin) return r.abort();
    const assets=path.resolve(process.env.BUILD_DIR || "dist/web-static");
    if(p==='/') return r.fulfill({contentType:'text/html',body:await fs.readFile(path.join(assets,'index.html'))});
    if(p.startsWith('/assets/')) return r.fulfill({path:path.join(assets,p)});
    if(p.includes('/fleet/chats')||p==='/api/sessions') return r.fulfill({json:{sessions:[],applied:{},total:0}});
    return r.fulfill({json:{hosts:[],machines:[],sessions:[],jobs:[],items:[],choices:[],requests:[],projects:[],overview:[],adapters:[]}});
   });
   await page.goto(origin+'/');
   await page.locator('.codex-navigation').waitFor();
   const metrics=await page.locator('.codex-navigation-items').evaluate(list=>({
    navOverflow:list.scrollWidth>list.clientWidth,
    links:[...list.children].filter(e=>e.getClientRects().length).map(e=>{
     const span=e.querySelector('.nav-label');
     return {id:e.className.split(' ')[0],label:span.textContent,visible:!!span.getClientRects().length,
      fits:span.getBoundingClientRect().right<=e.getBoundingClientRect().right&&span.scrollWidth<=span.clientWidth+1};
    })
   }));
   try {
    assert.equal(metrics.navOverflow,false);
    assert.ok(metrics.links.every(l=>l.visible&&l.fits));
    if(width>900){
     assert.equal(metrics.links.length,11);
     assert.equal(metrics.links.find(l=>l.id==='nav-item-logs').label,'Логи');
    } else {
     assert.deepEqual(metrics.links.map(l=>l.label),['Чаты','Новый чат','Поиск','Задачи','Процессы','Ещё']);
     await page.getByRole('button',{name:'Ещё',exact:true}).click();
     await page.locator('.chat-menu').getByRole('link',{name:/Логи/}).waitFor();
    }
    console.log(width+'px: labeled navigation fits');
   } catch(e){failures.push(width+'px: '+JSON.stringify(metrics)+' '+e.message);}
   await page.close();
  }
  assert.deepEqual(failures,[]);
 } finally {await browser.close();}
})().catch(e=>{console.error(e.message);process.exitCode=1;});
