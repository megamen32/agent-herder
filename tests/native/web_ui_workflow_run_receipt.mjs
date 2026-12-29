import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';
const {chromium}=await import(process.env.PLAYWRIGHT_MODULE||'playwright-core');
const root=path.resolve(process.env.BUILD_DIR||'dist/web-static'),origin='https://bezharness-workflow-receipt-fixture.test';
const name='fixture-workflow',runId='fixture-accepted-run';
const definition={name,source:'phase("Fixture");',revision:1,updated_at_ms:1000};
const run={id:runId,state:'queued',metadata:{workflow:name},created_at_ms:1000,updated_at_ms:1000};
const browser=await chromium.launch({executablePath:process.env.HERDER_FIXTURE_CHROMIUM});
const openEditor=async page=>{
 await page.getByRole('button',{name:'Сценарии'}).click();
 await page.getByRole('button',{name:'fixture workflow'}).click();
 await page.locator('.wf-technical > summary').click();
};
try {
 const observed=[];
 for(const mode of ['detail-fail','list-fail','post-refusal','ordinary-success']){
  const page=await browser.newPage({viewport:{width:1363,height:820}});
  let accepted=false,retryMode='none';const posts=[],reads=[],otherWrites=[];
  try {
   await page.route('**/*',async route=>{
    const url=new URL(route.request().url()),p=url.pathname,m=route.request().method();
    if(url.origin!==origin)return route.abort();
    if(p==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
    if(p.startsWith('/assets/'))return route.fulfill({path:path.join(root,p)});
    if(m==='POST'&&p===`/api/workflows/${name}/runs`){posts.push(route.request().postDataJSON());if(mode==='post-refusal')return route.fulfill({status:403,json:{error:'Synthetic start refused'}});accepted=true;return route.fulfill({json:{run_id:runId,status:'queued'}});}
    if(m!=='GET'){otherWrites.push([m,p]);return route.abort();}
    if(p==='/api/workflows')return route.fulfill({json:{workflows:[definition,{...definition,name:'other-fixture'}]}});
    if(p==='/api/workflows/other-fixture')return route.fulfill({json:{workflow:{...definition,name:'other-fixture'}}});
    if(p==='/api/workflows/other-fixture/graph')return route.fulfill({json:{graph:{revision:1,nodes:[]}}});
    if(p===`/api/workflows/${name}`)return route.fulfill({json:{workflow:definition}});
    if(p===`/api/workflows/${name}/graph`)return route.fulfill({json:{graph:{revision:1,nodes:[]}}});
    if(p==='/api/workflow-automations')return route.fulfill({json:{automations:[]}});
    if(p===`/api/workflow-runs/${runId}`){reads.push(p);return mode==='detail-fail'&&retryMode==='none'?route.fulfill({status:503,json:{error:'Synthetic detail unavailable'}}):route.fulfill({json:{run}});}
    if(p==='/api/workflow-runs'){reads.push(p);return (mode==='list-fail'&&accepted&&retryMode==='none'||retryMode==='failed')?route.fulfill({status:503,json:{error:'Synthetic list unavailable'}}):route.fulfill({json:{runs:accepted?[retryMode==='foreign'?{...run,metadata:{workflow:'other-fixture'}}:run]:[]}});}
    if(p===`/api/workflow-runs/${runId}/graph`)return route.fulfill({json:{graph:{nodes:[]}}});
    if(p===`/api/workflows/${name}/state`)return route.fulfill({json:{state:[]}});
    return route.fulfill({json:{sessions:[],total:0,applied:{},hosts:[],machines:[],jobs:[],items:[],choices:[],requests:[],projects:[],overview:[],adapters:[]}});
   });
   await page.goto(origin+'/?page=workflows');
   await openEditor(page);
   const start=page.getByRole('button',{name:'Запустить вручную'});
   await page.getByRole('textbox',{name:'Код workflow на TypeScript'}).waitFor();
   await start.click();await page.getByRole('button',{name:'Сохранить',exact:true}).waitFor();
   const message=(await page.locator('.workflow-operation-error').allTextContents()).join('');
   const receipt={accepted:message.includes('Запуск принят'),id:message.includes(runId),status:message.includes('В очереди'),incomplete:message.includes('сведения не загрузились'),refused:message.includes('Synthetic start refused'),disabled:await start.isDisabled()};
   const retry=page.getByRole('button',{name:'Повторить чтение запуска'});
   const retryAvailable=await retry.count()===1;
   let retryResolved=false,retryRetained=false,otherUnaffected=false;
   if(retryAvailable){
    const chooser=page.getByRole('combobox',{name:'Сценарий'});await chooser.selectOption('other-fixture');await page.waitForFunction(()=>document.querySelector('select[aria-label="Сценарий"]')?.value==='other-fixture'&&!document.querySelector('select[aria-label="Сценарий"]')?.disabled);
    otherUnaffected=await start.isEnabled()&&await retry.count()===0;
    await chooser.selectOption(name);await retry.waitFor();
    retryMode=mode==='detail-fail'?'failed':'foreign';await retry.click();await page.getByRole('button',{name:'Сохранить',exact:true}).waitFor();
    retryRetained=await retry.count()===1&&await start.isDisabled()&&(await page.locator('.workflow-operation-error').textContent()).includes(runId);
    retryMode='ok';await retry.click();await page.getByRole('button',{name:'Сохранить',exact:true}).waitFor();retryResolved=await retry.count()===0&&await start.isEnabled();
   }
   await page.getByRole('button',{name:/^Запуски$/}).click();
   const active=await page.getByRole('region',{name:'Активные запуски',exact:true}).getByText("fixture workflow",{exact:true}).count();
   observed.push({mode,receipt,retryAvailable,retryResolved,retryRetained,otherUnaffected,active,posts:posts.length,otherWrites,reads});
   assert.equal(posts.length,1,'never automatically issue second start POST');assert.equal(typeof posts[0].requestKey,'string');assert.deepEqual(posts[0].args,{});assert.deepEqual(otherWrites,[]);
  }finally{await page.close();}
 }
 console.log('workflow start receipt fixture',JSON.stringify(observed));
 const facts=observed.map(({reads,...entry})=>entry);
 assert.deepEqual(facts,[
  ...['detail-fail','list-fail'].map(mode=>({mode,receipt:{accepted:true,id:true,status:true,incomplete:true,refused:false,disabled:true},retryAvailable:true,retryResolved:true,retryRetained:true,otherUnaffected:true,active:1,posts:1,otherWrites:[]})),
  {mode:'post-refusal',receipt:{accepted:false,id:false,status:false,incomplete:false,refused:true,disabled:false},retryAvailable:false,retryResolved:false,retryRetained:false,otherUnaffected:false,active:0,posts:1,otherWrites:[]},
  {mode:'ordinary-success',receipt:{accepted:false,id:false,status:false,incomplete:false,refused:false,disabled:false},retryAvailable:false,retryResolved:false,retryRetained:false,otherUnaffected:false,active:1,posts:1,otherWrites:[]},
 ]);
 // Existing workflow mutations expose committed receipts even if a later overview refresh fails.
 const mutations=[];
 for(const mode of ['save-update','save-create','delete','toggle','save-refusal']){
  const page=await browser.newPage({viewport:{width:1363,height:820}});
  const other={...definition,name:'other-fixture'}, automation={automation_ref:'fixture-automation',workflow:name,enabled:false,revision:2,updated_at_ms:1000,trigger:{cron:'0 9 * * *'}};
  let committed=false,saved,overviewReads=0;const writes=[],newSource='phase("Synthetic edited");';
  try {
   await page.route('**/*',async route=>{
    const u=new URL(route.request().url()),p=u.pathname,m=route.request().method();
    if(u.origin!==origin)return route.abort();
    if(p==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
    if(p.startsWith('/assets/'))return route.fulfill({path:path.join(root,p)});
    if(m==='PUT'&&p===`/api/workflows/${name}`||m==='POST'&&p==='/api/workflows'){
      const input=route.request().postDataJSON();writes.push({m,p,input});if(mode==='save-refusal')return route.fulfill({status:409,json:{error:'Synthetic write refused'}});
      committed=true;saved={...definition,name:input.name??name,source:input.source,revision:mode==='save-create'?3:2,updated_at_ms:2000};return route.fulfill({json:{workflow:saved}});
    }
    if(m==='DELETE'&&p===`/api/workflows/${name}`){writes.push({m,p,revision:u.searchParams.get('revision')});committed=true;return route.fulfill({json:{workflow:definition}});}
    if(m==='PATCH'&&p==='/api/workflow-automations/fixture-automation'){writes.push({m,p,input:route.request().postDataJSON()});committed=true;return route.fulfill({json:{automation:{...automation,enabled:true,revision:3,updated_at_ms:2000,next_fire_at_ms:5000}}});}
    if(m!=='GET'){writes.push({m,p,unexpected:true});return route.abort();}
    if(p==='/api/workflows'){overviewReads++;return committed?route.fulfill({status:503,json:{error:'Synthetic overview unavailable'}}):route.fulfill({json:{workflows:[definition,other]}});}
    if(p==='/api/workflow-automations')return route.fulfill({json:{automations:[automation]}});
    if(p==='/api/workflow-runs')return route.fulfill({json:{runs:[]}});
    for(const item of [saved,definition,other].filter(Boolean)){
      if(p===`/api/workflows/${item.name}`)return route.fulfill({json:{workflow:item}});
      if(p===`/api/workflows/${item.name}/graph`)return route.fulfill({json:{graph:{revision:item.revision,nodes:[]}}});
    }
    return route.fulfill({json:{sessions:[],total:0,applied:{},hosts:[],machines:[],jobs:[],items:[],choices:[],requests:[],projects:[],overview:[],adapters:[]}});
   });
   await page.goto(origin+'/?page=workflows');await openEditor(page);const code=page.getByRole('textbox',{name:'Код workflow на TypeScript'});await code.waitFor();
   if(mode==='toggle'){await page.getByRole('button',{name:/Запускаются сами/}).click();await page.getByRole('switch',{name:`Включить ${name}`}).click();}
   else if(mode==='delete'){page.once('dialog',dialog=>dialog.accept());await page.getByRole('button',{name:'Удалить',exact:true}).click();}
   else {if(mode==='save-create'){await page.getByRole('button',{name:'Создать',exact:true}).click();await page.getByRole('textbox',{name:'Имя'}).fill('new-fixture');}await code.fill(newSource);await page.getByRole('button',{name:'Сохранить',exact:true}).click();}
   await page.waitForFunction(()=>!document.querySelector('.workflow-page button:disabled')||!Array.from(document.querySelectorAll('.workflow-page button')).some(b=>b.textContent==='Сохраняю…'));
   await page.locator('.workflow-operation-error').first().waitFor();
   const warning=(await page.locator('.workflow-operation-error').allTextContents()).join(' '),savedNotice=warning.includes('Сценарий сохранён'),deletedNotice=warning.includes('Сценарий удалён'),toggledNotice=warning.includes('Настройка автоматизации сохранена');
   const facts={mode,savedNotice,deletedNotice,toggledNotice,refreshFailed:warning.includes('Не удалось обновить список')&&warning.includes('Synthetic overview unavailable'),refused:warning.includes('Synthetic write refused'),overviewReads,writes};
   if(mode==='toggle'){facts.enabled=await page.getByRole('switch').getAttribute('aria-checked');facts.revision=await page.getByText(/ревизия 3/).count();}
   else if(mode==='delete'){
    await page.getByRole('button',{name:'other fixture'}).waitFor();
    assert.equal(await page.locator('textarea').count(),0);
    assert.equal(await page.getByRole('button',{name:'fixture workflow'}).count(),0);
    facts.options=await page.locator('.rows .wf-link').evaluateAll(nodes=>nodes.map(n=>n.textContent.replace(' ','-')));
    facts.selected=await page.locator('select[aria-label=Сценарий]').count();facts.source=await page.locator('textarea').count();facts.revision=await page.getByText(/^Ревизия /).count();
   }
   else {if(mode==='save-create')await page.locator('.wf-technical:not([open]) > summary').click();
   const picker=page.getByRole('combobox',{name:'Сценарий'});facts.options=await picker.locator('option').evaluateAll(nodes=>nodes.map(n=>n.value).filter(Boolean));facts.selected=await picker.inputValue();facts.source=await code.inputValue();facts.revision=await page.getByText(`Ревизия ${mode==='save-create'?3:mode==='save-refusal'?1:2}`,{exact:true}).count();}
   mutations.push(facts);
  }finally{await page.close();}
 }
 console.log('workflow write receipt mutations',JSON.stringify(mutations));
 const common={savedNotice:false,deletedNotice:false,toggledNotice:false,refreshFailed:true,refused:false,overviewReads:2};
 const edited='phase("Synthetic edited");';
 assert.deepEqual(mutations,[
  {...common,mode:'save-update',savedNotice:true,writes:[{m:'PUT',p:`/api/workflows/${name}`,input:{source:edited,expectedRevision:1}}],options:[name,'other-fixture'],selected:name,source:edited,revision:1},
  {...common,mode:'save-create',savedNotice:true,writes:[{m:'POST',p:'/api/workflows',input:{name:'new-fixture',source:edited}}],options:[name,'new-fixture','other-fixture'],selected:'new-fixture',source:edited,revision:1},
  {...common,mode:'delete',deletedNotice:true,writes:[{m:'DELETE',p:`/api/workflows/${name}`,revision:'1'}],options:['other-fixture'],selected:0,source:0,revision:0},
  {...common,mode:'toggle',toggledNotice:true,writes:[{m:'PATCH',p:'/api/workflow-automations/fixture-automation',input:{enabled:true,revision:2}}],enabled:'true',revision:1},
  {...common,mode:'save-refusal',refreshFailed:false,refused:true,overviewReads:1,writes:[{m:'PUT',p:`/api/workflows/${name}`,input:{source:edited,expectedRevision:1}}],options:[name,'other-fixture'],selected:name,source:edited,revision:1},
 ]);

 // Workflow cancellation uses the existing exact-run receipt. All writes here are synthetic intercepted requests.
 const cancellations=[];
 for(const mode of ['accepted-list-fail','accepted-stale-read','accepted-terminal','refused','unknown','foreign','decline','parallel','settled-same-ms','unknown-settled','unknown-older','refused-settled','manual-retry']){
  const page=await browser.newPage({viewport:{width:1363,height:820}});
  const runs=[{...run,id:'cancel-a',state:'queued',metadata:{workflow:'cancel-A'}},{...run,id:'cancel-b',state:'waiting',metadata:{workflow:'cancel-B'}},{...run,id:'cancel-c',state:'running',metadata:{workflow:'cancel-C'}},{...run,id:'cancel-d',state:'completed',metadata:{workflow:'cancel-D'}},{...run,id:'cancel-e',state:'cancelling',metadata:{workflow:'cancel-E'}}];
  let writes=[],dialogs=[],readCount=0,holdRead=false,releaseRead,oldReadStarted=false,releaseWrites=[],settledRead=false;
  page.on('dialog',async dialog=>{dialogs.push(dialog.message());if(mode==='decline')await dialog.dismiss();else await dialog.accept();});
  try{
   await page.route('**/*',async route=>{
    const u=new URL(route.request().url()),p=u.pathname,m=route.request().method();if(u.origin!==origin)return route.abort();
    if(p==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
    if(p.startsWith('/assets/'))return route.fulfill({path:path.join(root,p)});
    if(m==='POST'&&/^\/api\/workflow-runs\/cancel-[ab]\/cancel$/.test(p)){
     const id=p.split('/')[3];writes.push(id);
     if(mode==='parallel')await new Promise(resolve=>releaseWrites.push(resolve));
     if(mode==='manual-retry'&&writes.length===1)return route.fulfill({status:503,json:{error:'Synthetic response unavailable'}});
     if(['refused','refused-settled'].includes(mode))return route.fulfill({status:409,json:{error:'Synthetic cancel refused',admissionUnknown:false}});
     if(['unknown','unknown-settled','unknown-older'].includes(mode))return route.fulfill({status:409,json:{error:'Synthetic unknown',admissionUnknown:true}});
     const row=runs.find(x=>x.id===id);return route.fulfill({json:{run:{...row,id:mode==='foreign'?'foreign-id':id,state:mode==='accepted-terminal'?'cancelled':'cancelling',updated_at_ms:2000}}});
    }
    if(m!=='GET'){writes.push(m+':'+p);return route.abort();}
    if(p==='/api/workflows')return route.fulfill({json:{workflows:[definition]}});
    if(p===`/api/workflows/${name}`)return route.fulfill({json:{workflow:definition}});
    if(p===`/api/workflows/${name}/graph`)return route.fulfill({json:{graph:{revision:1,nodes:[]}}});
    if(p==='/api/workflow-automations')return route.fulfill({json:{automations:[]}});
    if(p==='/api/workflow-runs'){readCount++;if(holdRead){holdRead=false;oldReadStarted=true;await new Promise(resolve=>releaseRead=resolve);}if(writes.length&&!settledRead&&['accepted-list-fail','accepted-terminal','settled-same-ms'].includes(mode))return route.fulfill({status:503,json:{error:'Synthetic cancel list unavailable'}});return route.fulfill({json:{runs:settledRead?runs.map(row=>row.id==='cancel-a'?{...row,state:'cancelled',updated_at_ms:mode==='unknown-older'?500:2000}:row):runs}});}
    if(p.endsWith('/graph'))return route.fulfill({json:{graph:{nodes:[]}}});
    if(p.endsWith('/state'))return route.fulfill({json:{state:[]}});
    return route.fulfill({json:{sessions:[],total:0,applied:{},hosts:[],machines:[],jobs:[],items:[],choices:[],requests:[],projects:[],overview:[],adapters:[]}});
   });
   await page.goto(origin+'/?page=workflows');await page.locator('.workflow-run-row').first().waitFor();await page.getByRole('button',{name:/^Запуски$/}).click();
   const active=page.locator('section[aria-label="Активные запуски"],section[aria-label="Ждут ответа"]'),cancel=label=>active.getByRole('button',{name:`Остановить запуск ${label} (${label.toLowerCase()})`,exact:true});
   const buttons=await Promise.all(['cancel-A','cancel-B','cancel-C','cancel-E'].map(label=>cancel(label).count()));await page.getByRole('button',{name:/^Запуски$/}).click();
   const terminal=await page.getByRole('region',{name:'История запусков',exact:true}).getByRole('button',{name:'Остановить запуск cancel-D (cancel-d)',exact:true}).count();await page.getByRole('button',{name:/^Запуски$/}).click();
   if(!buttons[0]){cancellations.push({mode,buttons,terminal});continue;}
   const listResponse=()=>page.waitForResponse(res=>res.request().method()==='GET'&&new URL(res.url()).pathname==='/api/workflow-runs');
   const postResponse=()=>page.waitForResponse(res=>res.request().method()==='POST'&&new URL(res.url()).pathname==='/api/workflow-runs/cancel-a/cancel');
   const aRow=active.locator('.workflow-run-row').filter({hasText:'cancel A'});
   const refused=['refused','refused-settled'].includes(mode),unknown=['unknown','foreign','unknown-settled','unknown-older','manual-retry'].includes(mode);
   const failsRefresh=['accepted-list-fail','accepted-terminal','settled-same-ms'].includes(mode);
   let oldResponse;
   if(mode==='accepted-stale-read'){holdRead=true;oldResponse=listResponse();await active.getByRole('button',{name:/cancel A/}).click();for(let i=0;i<50&&!oldReadStarted;i++)await new Promise(r=>setTimeout(r,20));assert.equal(oldReadStarted,true);}
   const refreshed=!refused&&!unknown&&mode!=='decline'?listResponse():null;
   const posted=mode!=='decline'?postResponse():null;
   if(mode==='parallel'){
    await page.evaluate(()=>{const button=n=>document.querySelector(`button[aria-label="Остановить запуск ${n} (${n.toLowerCase()})"]`);button('cancel-A').click();button('cancel-A').click();button('cancel-B').click();});
    for(let i=0;i<50&&releaseWrites.length<2;i++)await new Promise(r=>setTimeout(r,20));releaseWrites.forEach(fn=>fn());
   }else await cancel('cancel-A').click();
   if(posted)await (await posted).finished();
   if(refreshed){const response=await refreshed;await response.finished();assert.equal(response.status(),failsRefresh?503:200);}
   if(refused)await active.locator('[role=alert] summary').click();
   else if(unknown)await active.getByText(/Исход отмены неизвестен/).waitFor();
   else if(mode==='accepted-terminal')await aRow.waitFor({state:'detached'});
   else if(mode!=='decline')await cancel('cancel-A').waitFor({state:'detached'});
   if(failsRefresh)await page.locator('[role=alert] details').filter({hasText:'Synthetic cancel list unavailable'}).locator('summary').first().click();
   if(mode==='parallel')await cancel('cancel-B').waitFor({state:'detached'});
   if(releaseRead){releaseRead();await (await oldResponse).finished();await page.getByText('Загружаю инспекцию…',{exact:true}).waitFor({state:'hidden'});await cancel('cancel-A').waitFor({state:'detached'});}
   let manualRetryAvailable=false,manualUnknownShown=false,manualBefore=0;
   if(mode==='manual-retry'){
    manualRetryAvailable=await cancel('cancel-A').isEnabled();manualUnknownShown=(await page.locator('.workflow-page').innerText()).includes('Исход отмены неизвестен');manualBefore=writes.length;
    if(manualRetryAvailable){const read=listResponse();await cancel('cancel-A').click();await (await read).finished();await cancel('cancel-A').waitFor({state:'detached'});}
   }

   if(['settled-same-ms','unknown-settled','unknown-older','refused-settled'].includes(mode)){
    settledRead=true;const read=listResponse();await aRow.click();
    const response=await read;await response.finished();assert.equal(response.status(),200);
    await aRow.waitFor({state:'detached'});
    await page.getByText('Загружаю инспекцию…',{exact:true}).waitFor({state:'hidden'});
   }

   let all=await page.locator('.workflow-page').innerText();const row=active.locator('.workflow-run-row').filter({hasText:'cancel A'}),otherEnabled=mode==='parallel'?await cancel('cancel-B').count()===0:await cancel('cancel-B').isEnabled();
   let terminalConfirmed=false;if(['accepted-terminal','settled-same-ms','unknown-settled','unknown-older','refused-settled'].includes(mode)){await page.getByRole('button',{name:/^Запуски$/}).click();const terminalRow=page.getByRole('region',{name:'История запусков',exact:true}).locator('.workflow-run-row').filter({hasText:'cancel A'});terminalConfirmed=await terminalRow.count()===1&&(await terminalRow.innerText()).includes('Отменён');all+=' '+await page.locator('.workflow-page').innerText();await page.getByRole('button',{name:/^Запуски$/}).click();}
   cancellations.push({mode,buttons,terminal,writes,confirmed:await row.count()===1&&(await row.innerText()).includes('Отменяется')&&await cancel('cancel-A').count()===0,terminalConfirmed,unknown:all.includes('Исход отмены неизвестен'),refusal:all.includes('Synthetic cancel refused'),refreshFailed:all.includes('Synthetic cancel list unavailable'),dialog:dialogs.every(text=>text.includes('cancel-A')||text.includes('cancel-B'))&&dialogs.length>0,otherEnabled,manualRetryAvailable,manualUnknownShown,manualBefore,dialogCount:dialogs.length,inspectionLoading:await page.getByText('Загружаю инспекцию…',{exact:true}).count(),aEnabled:await cancel('cancel-A').count()===1&&await cancel('cancel-A').isEnabled()});
  }finally{if(releaseRead)releaseRead();releaseWrites.forEach(fn=>fn());await page.close();}
 }
 console.log('workflow cancel receipts',JSON.stringify(cancellations));
 for(const item of cancellations){assert.deepEqual(item.buttons,[1,1,1,0],item.mode);assert.equal(item.terminal,0);assert.equal(item.dialog,true);assert.equal(item.otherEnabled,true);assert.deepEqual(item.writes,item.mode==='decline'?[]:item.mode==='parallel'?['cancel-a','cancel-b']:item.mode==='manual-retry'?['cancel-a','cancel-a']:['cancel-a']);const confirmed=['accepted-list-fail','accepted-stale-read','parallel','manual-retry'].includes(item.mode);assert.equal(item.confirmed,confirmed,item.mode);assert.equal(item.unknown,['unknown','foreign','unknown-older'].includes(item.mode),item.mode);assert.equal(item.refusal,item.mode==='refused',item.mode);assert.equal(item.refreshFailed,['accepted-list-fail','accepted-terminal'].includes(item.mode),item.mode);assert.equal(item.terminalConfirmed,['accepted-terminal','settled-same-ms','unknown-settled','unknown-older','refused-settled'].includes(item.mode),item.mode);assert.equal(item.inspectionLoading,0,item.mode);if(item.mode==='manual-retry'){assert.equal(item.manualRetryAvailable,true);assert.equal(item.manualUnknownShown,true);assert.equal(item.manualBefore,1);assert.equal(item.dialogCount,2);}assert.equal(item.aEnabled,['refused','decline','unknown','foreign'].includes(item.mode),item.mode);}


 // A terminal receipt for a different active run must remain visible before switching to History.
 const otherTerminal=[];
 for(const [state,failRead] of [['cancelled',true],['completed',true],['cancelled',false]]){
  const page=await browser.newPage({viewport:{width:1363,height:820}});
  const a={...run,id:'selected-a',state:'running',metadata:{workflow:'Selected A'}},b={...run,id:'other-b',state:'waiting',metadata:{workflow:'Other B'}};
  let writes=[],reads=0,dialogs=[];
  page.on('dialog',async dialog=>{dialogs.push(dialog.message());await dialog.accept();});
  try{
   await page.route('**/*',async route=>{
    const u=new URL(route.request().url()),p=u.pathname,m=route.request().method();if(u.origin!==origin)return route.abort();
    if(p==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
    if(p.startsWith('/assets/'))return route.fulfill({path:path.join(root,p)});
    if(m==='POST'&&p==='/api/workflow-runs/other-b/cancel'){writes.push(p);return route.fulfill({json:{run:{...b,state,updated_at_ms:2000}}});}
    if(m!=='GET'){writes.push(m+':'+p);return route.abort();}
    if(p==='/api/workflows')return route.fulfill({json:{workflows:[definition]}});
    if(p===`/api/workflows/${name}`)return route.fulfill({json:{workflow:definition}});
    if(p===`/api/workflows/${name}/graph`)return route.fulfill({json:{graph:{revision:1,nodes:[]}}});
    if(p==='/api/workflow-automations')return route.fulfill({json:{automations:[]}});
    if(p==='/api/workflow-runs'){reads++;return writes.length&&failRead?route.fulfill({status:503,json:{error:'Synthetic other list unavailable'}}):route.fulfill({json:{runs:[a,writes.length?{...b,state,updated_at_ms:2000}:b]}});}
    if(p.endsWith('/graph'))return route.fulfill({json:{graph:{nodes:[]}}});
    if(p.endsWith('/state'))return route.fulfill({json:{state:[]}});
    return route.fulfill({json:{sessions:[],total:0,applied:{},hosts:[],machines:[],jobs:[],items:[],choices:[],requests:[],projects:[],overview:[],adapters:[]}});
   });
   await page.goto(origin+'/?page=workflows');await page.locator('.workflow-run-row').first().waitFor();
   await page.getByRole('button',{name:/^Запуски$/}).click();const active=page.locator('section[aria-label="Активные запуски"],section[aria-label="Ждут ответа"]'),aRow=active.locator('.workflow-run-row').filter({hasText:'Selected A'}),bRow=active.locator('.workflow-run-row').filter({hasText:'Other B'});
   // The click may paint late: wait for the read it starts, or the inspector is compared before its inspection began.
   const inspected=page.waitForResponse(response=>new URL(response.url()).pathname==='/api/workflow-runs/selected-a/graph');
   await aRow.click();await (await inspected).finished();await page.waitForFunction(()=>!document.body.textContent.includes('Загружаю инспекцию…'));assert.equal(await aRow.getAttribute('aria-pressed'),'true');
   await page.locator('.wf-detail > details > summary').click();
   const inspector=page.getByRole('complementary',{name:'Инспекция workflow'}),before=await inspector.innerText(),readCount=reads;
   const refreshed=page.waitForResponse(response=>response.request().method()==='GET'&&new URL(response.url()).pathname==='/api/workflow-runs');
   await active.getByRole('button',{name:'Остановить запуск Other B (other-b)',exact:true}).click();
   const listResponse=await refreshed;await listResponse.finished();assert.equal(listResponse.status(),failRead?503:200);assert.ok(reads>readCount);
   await bRow.waitFor({state:'detached'});
   const warningLine=page.locator('.workflow-operation-error').filter({hasText:'Other B'});
   if(failRead)await warningLine.filter({hasText:'Synthetic other list unavailable'}).waitFor({state:'visible'});
   else await warningLine.waitFor({state:'hidden'});
   const text=await page.locator('.workflow-page').innerText();
   otherTerminal.push({state,failRead,visible:text.includes('Other B')&&!text.includes('other-b')&&text.includes(state==='cancelled'?'Отменён':'Завершён'),warning:text.includes('Не удалось обновить список'),selected:await aRow.getAttribute('aria-pressed')==='true'&&(await inspector.innerText())===before,writes,dialogs:dialogs.length===1&&dialogs[0].includes('Other B')});
   await page.getByRole('button',{name:/^Запуски$/}).click();const history=page.getByRole('region',{name:'История запусков',exact:true});assert.ok((await history.locator('.workflow-run-row').filter({hasText:'Other B'}).innerText()).includes(state==='cancelled'?'Отменён':'Завершён'));
  }finally{await page.close();}
 }
 console.log('other workflow terminal receipt visibility',JSON.stringify(otherTerminal));
 assert.deepEqual(otherTerminal,[['cancelled',true],['completed',true],['cancelled',false]].map(([state,failRead])=>({state,failRead,visible:true,warning:failRead,selected:true,writes:['/api/workflow-runs/other-b/cancel'],dialogs:true})));

}finally{await browser.close();}
