import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';
const {chromium}=await import(process.env.PLAYWRIGHT_MODULE||'playwright-core');
const root=path.resolve('dist/web-static'),origin='https://bezharness-inspector-fixture.test';
const browser=await chromium.launch({executablePath:process.env.HERDER_FIXTURE_CHROMIUM});
try {
 const page=await browser.newPage({viewport:{width:1363,height:820}});page.setDefaultTimeout(10000);
 try {
 const hostId='body-fixture',harness='chatgpt',idA='chatgpt::11111111-2222-4333-8444-555555555555',idB='chatgpt::22222222-2222-4333-8444-555555555555';
 const ids=[idA,idB],sessions=ids.map((id,i)=>({id,harness,hostId,title:`Body fixture ${i}`,cwd:'/fixture',status:'idle',messageCount:0,meta:{}}));
 const hash=id=>'#/session/'+encodeURIComponent(harness+':'+id),writes=[],lookups=[];
 await page.addInitScript(({hostId,harness,ids})=>{
   localStorage.setItem('agent-herder.outbox',JSON.stringify(ids.map((id,i)=>({inputId:`body-${i}`,sessionKey:harness+':'+id,hostId,text:`waiting-${i}`,mode:'queue',createdAt:Date.now(),status:'pending'}))));
   const native=window.fetch.bind(window);
   window.fixtureBody={entered:0,aborted:0,polled:[]};
   window.fetch=async(input,init)=>{
     const url=new URL(typeof input==='string'?input:input.url,location.href);
     if(url.pathname.endsWith('/message-status')){
       const key=url.searchParams.get('inputId');window.fixtureBody.polled.push(key);
       if(key==='body-0'&&!window.fixtureBody.entered){
         // Simulate the Fetch seam after successful headers, before the body read.
         return {ok:true,status:200,json:()=>new Promise((resolve,reject)=>{
            ++window.fixtureBody.entered;
            const abort=()=>{++window.fixtureBody.aborted;reject(new DOMException('aborted body','AbortError'));};
            if(init.signal.aborted)abort();else init.signal.addEventListener('abort',abort,{once:true});
         })};
       }
     }
     return native(input,init);
   };
 },{hostId,harness,ids});
 await page.route('**/*',async route=>{
   const url=new URL(route.request().url()),method=route.request().method();
   if(url.origin!==origin)return route.abort();
   if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
   if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
   if(method!=='GET'){writes.push([method,url.pathname]);return route.abort();}
   if(url.pathname==='/api/fleet/hosts')return route.fulfill({json:{hosts:[],complete:true,defaultHostId:hostId,scopeKey:'fixture'}});
   if(url.pathname==='/api/fleet/inventory')return route.fulfill({json:{hosts:[],pages:[],scopeKey:'fixture'}});
   if(url.pathname.endsWith('/details')){const id=decodeURIComponent(url.pathname.split('/').at(-2));return route.fulfill({json:{session:sessions.find(s=>s.id===id),messages:[],history:{complete:true}}});}
   if(url.pathname.endsWith('/message-status')){const inputId=url.searchParams.get('inputId');assert.equal(url.searchParams.get('hostId'),hostId);lookups.push(inputId);return route.fulfill({json:inputId==='body-0'?{inputId,pending:true}:{inputId}});}
   if(url.pathname==='/api/adapters')return route.fulfill({json:{adapters:[{id:harness,active:true,capabilities:{}}]}});
   return route.fulfill({json:{sessions,total:2,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
 });
 await page.goto(origin+'/'+hash(idA));
 const verify=id=>page.waitForFunction(({hostId,harness,id})=>{const s=document.querySelector('.chat-pane')?.dataset;return s?.detailsVerified==='true'&&s.hostId===hostId&&s.harness===harness&&s.nativeSessionId===id;},{hostId,harness,id});
 await verify(idA);await page.waitForFunction(()=>window.fixtureBody.entered===1);
 await page.evaluate(hash=>location.hash=hash,hash(idB));
 await verify(idB);await page.waitForFunction(()=>window.fixtureBody.aborted===1);
 await page.waitForFunction(()=>JSON.parse(localStorage.getItem('agent-herder.outbox')).find(e=>e.inputId==='body-1').status==='unknown');
 const before=await page.evaluate(()=>({trace:window.fixtureBody,rows:JSON.parse(localStorage.getItem('agent-herder.outbox'))}));
 console.log('obsolete body abort and current malformed receipt',JSON.stringify({before,lookups,writes}));
 assert.deepEqual(writes,[]);
 assert.equal(before.rows.find(e=>e.inputId==='body-0').status,'pending','obsolete aborted body cannot mutate previous waiting entry');
 assert.equal(before.rows.find(e=>e.inputId==='body-1').status,'unknown','current malformed receipt must remain unknown');
 await page.evaluate(hash=>location.hash=hash,hash(idA));await verify(idA);await page.waitForFunction(()=>window.fixtureBody.polled.filter(k=>k==='body-0').length>=2);
 const row=page.locator('.composer-queue-item').filter({hasText:'waiting-0'});await row.getByRole('button',{name:'Подробнее о сообщении очереди'}).click();await row.getByRole('button',{name:'Отменить сообщение очереди'}).waitFor();
 assert.deepEqual(writes,[]);console.log('obsolete-body fixture: waiting retained, current malformed remains unknown, no writes');
 } finally {await page.close();}
} finally {await browser.close();}
