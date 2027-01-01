import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';

const {chromium}=await import(process.env.PLAYWRIGHT_MODULE||'playwright-core');
const root=path.resolve(process.env.HERDER_FIXTURE_WEB||'dist/web-static');
const origin='https://stored-copy-fixture.test';
const baseline=process.env.HERDER_FIXTURE_BASELINE==='1';
const browser=await chromium.launch({executablePath:process.env.HERDER_FIXTURE_CHROMIUM,args:['--disable-background-timer-throttling','--disable-renderer-backgrounding','--disable-backgrounding-occluded-windows']});
const hostId='copy-host',harness='claude',id='sample';
const link='/'+ '#/session/'+encodeURIComponent(`${harness}:${id}`)+'?hostId='+hostId;
const session={id,harness,hostId,title:'Stored chat title',cwd:'/fixture',status:'idle',lastActivity:'2026-12-30T20:00:00Z',messageCount:50};
const messages=Array.from({length:50},(_,i)=>({id:`msg-${i}`,role:i%2?'user':'assistant',parts:[{type:'text',text:`Stored message ${i}`}]}));
const options={hosts:[{hostId,label:hostId}],cwds:['/fixture'],harnesses:[harness],projects:[]};
const originalScope='a'.repeat(64), anotherScope='b'.repeat(64);
let delayed=false,denied=false,scope=originalScope;
const serve=async context=>{
 await context.route('**/*',async route=>{
  const url=new URL(route.request().url()),resource=url.pathname;
  if(url.origin!==origin)return route.abort();
  if(resource==='/'||resource==='/unfinished')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
  if(resource.startsWith('/assets/'))return route.fulfill({path:path.join(root,resource)});
  const send=(json,status=200)=>route.fulfill({json,status}).catch(()=>{});
  if(resource==='/api/fleet/cache-identity')return denied?send({},401):send({scope,localHostId:hostId});
  const slow=delayed;
  if(slow&&(/\/api\/(fleet\/(hosts|inventory|chats)|sessions|progress|session-reference)/.test(resource)))
   await new Promise(resolve=>setTimeout(resolve,20000));
  if(resource==='/api/fleet/hosts')return send({hosts:[],complete:true,defaultHostId:hostId,scopeKey:'fixture'});
  if(resource==='/api/fleet/inventory')return send({hosts:[],pages:[],scopeKey:'fixture'});
  if(resource==='/api/fleet/chats'){
   const q=url.searchParams;
   return send({sessions:[{...session,title:slow?'Fresh chat title':session.title}],total:1,nextCursor:null,
    counts:{total:1,working:0,waiting:0,byHarness:[]},options,applied:{hostId:q.get('host'),cwd:q.get('folder'),
    project:q.get('project'),harness:q.get('harness'),sort:q.get('sort'),showAll:q.get('includeFinished')==='1'}});
  }
  if(resource.endsWith('/details')){
   const quick=url.searchParams.has('quick');
   const fresh={id:'fresh',role:'assistant',parts:[{type:'text',text:'Fresh message'}]};
   return send({session,messages:slow?[...messages.slice(quick?-11:0),fresh]:messages.slice(quick?-12:0),history:{source:'fixture',complete:!quick}});
  }
  if(resource.endsWith('/transcript'))return send({},503);
  if(resource.startsWith('/api/session-reference/'))return send({error:'session_reference_unknown'},404);
  if(resource==='/api/progress')return send({isError:false,structuredContent:url.searchParams.get('tool')==='goal_list'
    ?{tasks:[{id:'one',topic:'fixture',title:slow?'Fresh task':'Stored task',state:'blocked',at:'2026-12-30T20:00:00Z'}],topics:['fixture']}
    :{runs:[]}});
  return send({sessions:[],total:0,hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]});
 });
};
const context=await browser.newContext({viewport:{width:1363,height:820}});
const page=await context.newPage();
page.on('pageerror',error=>console.error('page error:',error.message));
const tasks=target=>target.frameLocator('iframe[title="Общий список дел"]');
const seen=async(target,{root,token})=>{
 const result=await target.waitForFunction(({root,token})=>{
  if(document.querySelector(root)?.textContent?.includes(token))return {ms:Math.round(performance.now()-window.fixtureShellReady)};
 },{root,token},{timeout:50000});
 return (await result.jsonValue()).ms;
};
try {
 await context.addInitScript(()=>{
  window.fixtureShellReady=0;
  const observer=new MutationObserver(()=>{
   if(document.querySelector('.oc-app')){window.fixtureShellReady=performance.now();observer.disconnect();}
  });
  observer.observe(document,{subtree:true,childList:true});
 });
 await serve(context);
 await page.goto(origin+link);
 await page.locator('.message-column').getByText('Stored message 0',{exact:true}).waitFor();
 await page.locator('.session-list').getByText('Stored chat title',{exact:true}).first().waitFor();
 if(!baseline)await page.waitForFunction(()=>new Promise(resolve=>{
  const request=indexedDB.open('agent-herder-session-views');
  request.onsuccess=()=>{const db=request.result;const read=db.transaction('views').objectStore('views').count();read.onsuccess=()=>{db.close();resolve(read.result>=2);};};
 }));
 await page.locator('.nav-item-unfinished').click();
 await tasks(page).getByText('Stored task',{exact:true}).waitFor();
 if(!baseline)await page.waitForFunction(()=>new Promise(resolve=>{
  const request=indexedDB.open('agent-herder-session-views');
  request.onsuccess=()=>{const db=request.result;const read=db.transaction('views').objectStore('views').getAllKeys();read.onsuccess=()=>{db.close();resolve(read.result.some(key=>String(key).includes('work-board')));};};
 }));
 const chatPage=await context.newPage(),boardPage=page;
 await boardPage.locator('.nav-item-chat').click();
 await boardPage.locator('iframe[title="Общий список дел"]').waitFor({state:'detached'});
 delayed=true;
 const chat=chatPage.locator('.message-column'), list=chatPage.locator('.session-list');
 await chatPage.goto(origin+link);
 const chatAndList=await Promise.all([
  seen(chatPage,{root:'.message-column',token:baseline?'Fresh message':'Stored message 18'}),
  seen(chatPage,{root:'.session-list',token:baseline?'Fresh chat title':'Stored chat title'}),
 ]);
 await boardPage.bringToFront();
 const boardStart=await boardPage.locator('.nav-item-unfinished').evaluate(el=>{
  const now=performance.timeOrigin+performance.now();el.click();return now;
 });
 const frame=await boardPage.locator('iframe[title="Общий список дел"]').elementHandle().then(el=>el.contentFrame());
 const shown=await frame.waitForFunction(({token,boardStart})=>{
  const task=[...document.querySelectorAll('#board b')].find(el=>el.textContent===token&&el.getClientRects().length);
  return task&&Math.round(performance.timeOrigin+performance.now()-boardStart);
 },{token:baseline?'Fresh task':'Stored task',boardStart},{timeout:26000});
 const first=[...chatAndList,await shown.jsonValue()];
 console.log(JSON.stringify({baseline,firstPaintMs:{chat:first[0],chatList:first[1],work:first[2]}}));
 if(!baseline){
  assert.ok(first.every(ms=>ms<300),`copy paint not under 300 ms: ${first}`);
  await chatPage.bringToFront();
  await chat.getByText('Stored message 18',{exact:true}).evaluate(el=>el.scrollIntoView({block:'start'}));
  const top=()=>chat.getByText('Stored message 18',{exact:true}).evaluate(el=>el.getBoundingClientRect().top-el.closest('.chat-scroll').getBoundingClientRect().top);
  const before=await top();
  const unknown=await context.newPage();
  await unknown.goto(origin+'/#/session/session%3Asession%3Aunknown');
  await unknown.getByRole('status',{name:'Открываю чат…'}).waitFor();
  assert.equal(await unknown.locator('.chat-welcome').count(),0);
  await Promise.all([chat.getByText('Fresh message',{exact:true}).waitFor({timeout:26000}),
   list.getByText('Fresh chat title',{exact:true}).first().waitFor({timeout:26000}),
   tasks(boardPage).getByText('Fresh task',{exact:true}).waitFor({timeout:26000})]);
  assert.ok(Math.abs((await top())-before)<2,'refresh moved the reading anchor');
  assert.equal(await chat.getByText('Сохранённая копия',{exact:false}).count(),0);
  await unknown.getByText('Этой сессии в пастухе уже нет',{exact:true}).waitFor({timeout:26000});
  await Promise.all([chatPage.close(),boardPage.close(),unknown.close()]);
  const signedInAsAnother=await context.newPage();
  scope=anotherScope;
  await signedInAsAnother.goto(origin+link);
  await signedInAsAnother.waitForFunction(()=>localStorage.getItem('agent-herder.cache-account')==='b'.repeat(64));
  await signedInAsAnother.waitForFunction(()=>new Promise(resolve=>{
   const request=indexedDB.open('agent-herder-session-views');
   request.onsuccess=()=>{const db=request.result,read=db.transaction('views').objectStore('views').getAllKeys();read.onsuccess=()=>{db.close();resolve(read.result.every(key=>JSON.parse(key)[0]==='b'.repeat(64)));};};
  }));
  assert.equal(await signedInAsAnother.locator('.cached-view-notice').count(),0);
  assert.equal(await signedInAsAnother.getByText('Stored message 18',{exact:true}).count(),0);
  delayed=false;
  await signedInAsAnother.reload();
  await signedInAsAnother.locator('.message-column').getByText('Stored message 0',{exact:true}).waitFor();
  await signedInAsAnother.waitForFunction(()=>new Promise(resolve=>{
   const request=indexedDB.open('agent-herder-session-views');
   request.onsuccess=()=>{const db=request.result,read=db.transaction('views').objectStore('views').count();read.onsuccess=()=>{db.close();resolve(read.result>0);};};
  }));
  await signedInAsAnother.close();
  delayed=true;denied=true;
  const visitor=await context.newPage();
  await visitor.goto(origin+link);
  await visitor.waitForFunction(()=>new Promise(resolve=>{
   const request=indexedDB.open('agent-herder-session-views');
   request.onsuccess=()=>{const db=request.result,read=db.transaction('views').objectStore('views').count();read.onsuccess=()=>{db.close();resolve(read.result===0);};};
  }));
  assert.equal(await visitor.getByText('Stored message 18',{exact:true}).count(),0);
  delayed=false;denied=false;
  const broken=await browser.newContext();
  await broken.addInitScript(()=>Object.defineProperty(window,'indexedDB',{get(){throw new DOMException('refused','SecurityError');}}));
  await serve(broken);
  const fallback=await broken.newPage();
  await fallback.goto(origin+link);
  await fallback.locator('.message-column').getByText('Stored message 0',{exact:true}).waitFor();
  await broken.close();
 }
} finally { await browser.close(); }
