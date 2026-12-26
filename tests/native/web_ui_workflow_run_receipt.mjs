import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';
const {chromium}=await import(process.env.PLAYWRIGHT_MODULE||'playwright-core');
const root=path.resolve(process.env.BUILD_DIR||'dist/web-static'),origin='https://bezharness-workflow-receipt-fixture.test';
const name='fixture-workflow',runId='fixture-accepted-run';
const definition={name,source:'phase("Fixture");',revision:1,updated_at_ms:1000};
const run={id:runId,state:'queued',metadata:{workflow:name},created_at_ms:1000,updated_at_ms:1000};
const browser=await chromium.launch({executablePath:process.env.HERDER_FIXTURE_CHROMIUM});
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
    retryRetained=await retry.count()===1&&await start.isDisabled()&&(await page.locator('.workflow-operation-error').innerText()).includes(runId);
    retryMode='ok';await retry.click();await page.getByRole('button',{name:'Сохранить',exact:true}).waitFor();retryResolved=await retry.count()===0&&await start.isEnabled();
   }
   await page.getByRole('button',{name:/Активные запуски/}).click();
   const active=await page.getByRole('region',{name:'Активные запуски',exact:true}).getByText(name,{exact:true}).count();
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
}finally{await browser.close();}
