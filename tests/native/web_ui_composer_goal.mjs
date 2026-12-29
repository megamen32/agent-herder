import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || 'playwright-core');
const root = path.resolve(process.env.BUILD_DIR || 'dist/web-static');
const origin = 'https://bezharness-goal-fixture.test';
const id = 'chatgpt::11111111-2222-4333-8444-555555555555';
const hostId='fixture-host';
const browser = await chromium.launch({executablePath:process.env.HERDER_FIXTURE_CHROMIUM});
for (const [width,harness] of [[1363,'chatgpt'],[390,'opencode'],[1363,'codex']]) {
  const key=harness+':'+id;
  const session={id,harness,hostId,title:'Fixture only',cwd:'/workspace/fixture',status:'idle',messageCount:0,meta:{}};
  const supported=harness!=='codex';
  const page = await browser.newPage({viewport:{width,height:820}});
  page.setDefaultTimeout(15000);
  const mutations = [], obsoleteReads = [];
  let activeReads = 0, unfinishedReads = 0;
  try {
    await page.context().route('**/*', async route => {
      const url = new URL(route.request().url()), method = route.request().method();
      if (url.origin !== origin) return route.abort();
      if (url.pathname === '/') return route.fulfill({ contentType:'text/html', body:await fs.readFile(path.join(root,'index.html')) });
      if (url.pathname.startsWith('/assets/')) return route.fulfill({ path:path.join(root,url.pathname) });
      if (method === 'POST' && url.pathname.endsWith('/message')) { const body=route.request().postDataJSON(); mutations.push(body); return route.fulfill({json:{ok:true,admitted:true,inputId:body.inputId,turnId:'fixture-turn'}}); }
      if (method !== 'GET') { mutations.push({unexpected:method+' '+url.pathname}); return route.abort(); }
      if (url.pathname === '/api/fleet/hosts') return route.fulfill({json:{hosts:[],complete:true,defaultHostId:hostId,scopeKey:'fixture'}});
      if (url.pathname === '/api/fleet/inventory') return route.fulfill({json:{hosts:[],pages:[],scopeKey:'fixture'}});
      if (url.pathname.startsWith('/api/autopilot/goals/')) {
        obsoleteReads.push(url.pathname);
        return route.fulfill({json:{available:false,goal:null,reason:'goal_control_not_ported'}});
      }
      if (url.pathname === '/api/sessions/activity/goals') {
        obsoleteReads.push(url.pathname);
        return route.fulfill({json:{goals:[],source:'unavailable',reason:'runtime_state_unavailable'}});
      }
      if (url.pathname === '/api/sessions/active') {
        activeReads++;
        return route.fulfill({json:{sessions:[{id:'working-fixture',harness:'codex',title:'Working title',status:'running',activity:{state:'active'}}],partial:false}});
      }
      if (url.pathname === '/api/unfinished') {
        unfinishedReads++;
        return route.fulfill({json:{items:[],degraded:[],readAtMs:Date.now()}});
      }
      if (url.pathname.startsWith('/api/sessions/') && url.pathname.endsWith('/details')) return route.fulfill({json:{session,messages:[]}});
      return route.fulfill({json:{sessions:[session],total:1,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
    });
    await page.goto(origin+'/#/session/'+encodeURIComponent(key));
    const message = page.locator('form.composer textarea').first();
    await message.waitFor({timeout:8000});
    const link = page.locator('.composer-goal-link').getByRole('link',{name:/Незавершённая работа/});
    await link.waitFor();
    assert.equal(await link.getAttribute('href'),'/?page=unfinished');
    assert.equal(await page.getByRole('region',{name:'Цель автопилота'}).count(),0);
    assert.equal(await page.getByRole('textbox',{name:'Текст цели'}).count(),0);
    await message.fill('Несохранённое сообщение');
    await page.getByRole('button',{name:'Добавить',exact:true}).click();
    const menuLink = page.getByRole('menuitem',{name:/Незавершённая работа/});
    assert.equal(await menuLink.getAttribute('href'),'/?page=unfinished');
    assert.equal(await page.getByRole('menuitem',{name:/^Цель/}).count(),supported?1:0);
    const [unfinished] = await Promise.all([page.waitForEvent('popup'),menuLink.click()]);
    unfinished.setDefaultTimeout(5000);
    await unfinished.getByText('Начатые и брошенные сессии').click();
    assert.equal(new URL(unfinished.url()).search,'?page=unfinished');
    await unfinished.getByText('Незаконченной работы не нашлось.').waitFor();
    assert.equal(unfinishedReads,1);
    await unfinished.close();
    assert.equal(await message.inputValue(),'Несохранённое сообщение');
    if (supported) {
      await page.getByRole('button',{name:'Добавить',exact:true}).click();
      await page.getByRole('menuitem',{name:/^Цель/}).click();
      assert.equal(await message.inputValue(),'/goal Несохранённое сообщение');
      // The command schedules focus and caret placement on the next frame.
      await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(resolve)));
    }
    const seed='/goal Починить синтетические тесты';
    await message.fill(seed);
    const firstSend=supported?page.waitForRequest(r=>r.method()==='POST'&&r.url().endsWith('/message')):null;
    await message.press('Enter');
    if(supported){
      await firstSend;
      await page.waitForFunction(()=>document.querySelector('form.composer textarea')?.value==='');
      assert.equal(mutations.length,1); assert.equal(mutations[0].message,seed); assert.equal(mutations[0].hostId,hostId);
      await message.fill('/goal off');
      const offSend=page.waitForRequest(r=>r.method()==='POST'&&r.url().endsWith('/message'));
      await page.getByRole('button',{name:'Отправить сообщение',exact:true}).click();
      await offSend;
      await page.waitForFunction(()=>document.querySelector('form.composer textarea')?.value==='');
      assert.equal(mutations.length,2); assert.equal(mutations[1].message,'/goal off');
      await message.fill('/goal form fixture');
      const formSend=page.waitForResponse(r=>r.request().method()==='POST'&&r.url().endsWith('/message'));
      await page.locator('form.composer').evaluate(form=>form.requestSubmit());
      await formSend;
      assert.equal(mutations.length,3); assert.equal(mutations[2].message,'/goal form fixture');
      await message.fill('/goal queue fixture');
      const sendButton=page.getByRole('button',{name:'Отправить сообщение',exact:true});
      const bounds=await sendButton.boundingBox();
      await page.mouse.move(bounds.x+bounds.width/2,bounds.y+bounds.height/2);
      await page.mouse.down();
      const chooser=page.getByRole('dialog',{name:'Выберите режим отправки'});
      await chooser.waitFor();
      await page.mouse.up();
      const modeSend=page.waitForResponse(r=>r.request().method()==='POST'&&r.url().endsWith('/message'));
      await chooser.getByRole('button',{name:/Queue/}).click();
      await modeSend;
      assert.equal(mutations.length,4); assert.equal(mutations[3].message,'/goal queue fixture'); assert.equal(mutations[3].mode,'queue');
    } else {
      await page.getByText(/Команда \/goal требует текст и поддерживаемую сессию; сообщение не отправлено/).waitFor();
      assert.equal(await message.inputValue(),seed); assert.deepEqual(mutations,[]);

    }
    await message.fill('/goal');
    await message.press('Enter');
    await page.getByText(/сообщение не отправлено/).waitFor();
    assert.equal(await message.inputValue(),'/goal');
    assert.equal(mutations.length,supported?4:0);
    assert.equal(await page.getByRole('button',{name:'Поставить цель'}).count(),0);
    assert.equal(await page.getByRole('button',{name:'Снять активную цель'}).count(),0);
    assert.ok(activeReads>0);
    assert.deepEqual(obsoleteReads,[]);
    console.log(width+'px '+harness+': unfinished link; native command fixtures '+mutations.length+'; unsupported/empty local refusal; zero obsolete reads');
  } catch(error) { console.error((await page.locator('body').innerText()).slice(-900)); throw error; } finally { await page.context().close(); }
}
// New local session form: all reads and the create mutation are synthetic intercepted HTTP.
for(const [width,scenario] of [[390,'start'],[1440,'start'],[1440,'settings'],[1440,'unconfirmed']]) {
const failed=scenario==='unconfirmed';
const createPage=await browser.newPage({viewport:{width,height:820}});
createPage.setDefaultTimeout(10000);
let releaseOldCwd, releaseCreate;
try {
  const old={id:'old-fixture',harness:'codex',hostId,title:'Previous chat',cwd:'/fixture',status:'idle',messageCount:0,meta:{}};
  const created={...old,id:'created-fixture',title:'Created chat',cwd:'/fixture/current'};
  const reads=[],writes=[],messages=[];
  let createdVisible=false;
  const heldCwd=new Promise(resolve=>{releaseOldCwd=resolve;});
  const heldCreate=new Promise(resolve=>{releaseCreate=resolve;});
  await createPage.route('**/*',async route=>{
    const url=new URL(route.request().url()),method=route.request().method();
    if(url.origin!==origin)return route.abort();
    if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
    if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
    if(url.pathname==='/api/fleet/create'&&method==='POST'){
      writes.push(route.request().postDataJSON());
      await heldCreate;createdVisible=true;
      return route.fulfill({json:{state:'created',inputId:writes[0].inputId,address:{hostId,harness:writes[0].harness,nativeSessionId:created.id}}});
    }
    if(url.pathname===`/api/sessions/${writes[0]?.harness}/${created.id}/message`&&method==='POST'){
      messages.push(route.request().postDataJSON());
      return route.fulfill({json:{admitted:!failed,inputId:messages[0].inputId}});
    }
    if(method!=='GET')return route.abort();
    if(url.pathname==='/api/fleet/hosts')return route.fulfill({json:{hosts:[{hostId,label:'Test',state:'ready',expiresAt:Date.now()+60000,createHarnesses:['opencode','codex']}],complete:true,defaultHostId:hostId,scopeKey:'fixture'}});
    if(url.pathname==='/api/fleet/inventory')return route.fulfill({json:{hosts:[],pages:[{hostId,sessions:[{address:{hostId,harness:'opencode',nativeSessionId:'example'},project:{launchCwd:'/work/example'}}]}],scopeKey:'fixture'}});
    if(url.pathname==='/api/adapters'){
      reads.push('adapters');
      return route.fulfill({json:{adapters:[{id:'fast-agent',name:'Fast Agent',active:true,ready:true,status:'active'},{id:'codex',name:'Codex',active:true,ready:true,status:'active'}]}});
    }
    if(url.pathname==='/api/models'){
      reads.push('models:'+url.searchParams.get('harness'));
      return route.fulfill({json:{models:url.searchParams.get('harness')==='codex'?['fixture/model']:[],refreshing:false}});
    }
    if(url.pathname==='/api/fs/dirs'){
      const cwd=url.searchParams.get('path');reads.push('dirs:'+cwd);
      if(cwd==='/fixture/old'){
        await heldCwd;return route.fulfill({json:{dirs:[{name:'old-folder',path:'/fixture/old-folder'}]}});
      }
      return route.fulfill({json:{dirs:cwd==='/fixture/current'?[{name:'current-folder',path:'/fixture/current-folder'}]:[]}});
    }
    if(url.pathname.endsWith('/details'))return route.fulfill({json:{session:decodeURIComponent(url.pathname).includes(created.id)?created:old,messages:[],history:{complete:true}}});
    if(url.pathname.endsWith('/inspect'))return route.fulfill({status:503,json:{error:'fixture unavailable'}});
    return route.fulfill({json:{sessions:createdVisible?[created,old]:[old],total:createdVisible?2:1,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
  });
  await createPage.goto(origin+'/#/session/'+encodeURIComponent('codex:'+old.id));
  await createPage.getByText('Previous chat',{exact:true}).first().waitFor();
  await createPage.getByRole('button',{name:'Новый чат',exact:true}).first().click();
  const form=createPage.locator('.composer-create-panel');
  await form.waitFor();
  const task=form.getByPlaceholder('Что нужно сделать?');
  assert.ok(await task.evaluate(el=>el===document.activeElement));
  assert.ok(await task.evaluate(el=>el.offsetHeight>=120));
  await task.fill('Проверь проект');
  const submit=form.getByRole('button',{name:'Начать',exact:true});
  await form.getByText(/OpenCode · Test · example/).waitFor();
  assert.equal(await form.locator('.cwd-suggestions').count(),0);
  assert.ok(await submit.evaluate(el=>el.getBoundingClientRect().right<=innerWidth && el.getBoundingClientRect().bottom<=innerHeight));
  if(scenario!=='settings'){
    created.harness='opencode';
    releaseCreate();await submit.click();
    if(failed){
      await form.getByRole('alert').waitFor();
      assert.equal(await task.inputValue(),'Проверь проект');
      assert.ok(await submit.isDisabled());
    }else await createPage.waitForFunction(id=>document.querySelector('.chat-pane')?.dataset.nativeSessionId===id,created.id);
    assert.equal(writes.length,1);assert.equal(writes[0].cwd,'/work/example');assert.equal(writes[0].model,undefined);
    assert.deepEqual(messages.map(m=>m.message),['Проверь проект']);
    console.log(`${width}: focused task, one press, one creation and one message${failed?', retained task after unconfirmed delivery':''}`);continue;
  }
  await form.getByText('Изменить').click();
  await form.locator('.cwd-picker input').click();
  await form.locator('.cwd-suggestions').getByText('example',{exact:true}).click();
  assert.equal(await form.locator('.cwd-suggestions').count(),0);
  const models=createPage.waitForResponse(res=>new URL(res.url()).pathname==='/api/models'&&new URL(res.url()).searchParams.get('harness')==='codex',{timeout:10000});
  await Promise.all([form.locator('.composer-create-row select').first().selectOption('codex'),models]);
  await form.getByRole('option',{name:'fixture/model'}).waitFor({state:'attached'});
  await form.getByLabel('Модель').selectOption('fixture/model');
  await form.getByLabel('Режим Codex').selectOption('fast');
  const cwd=form.locator('.cwd-picker input');
  const oldRead=createPage.waitForRequest(req=>new URL(req.url()).pathname==='/api/fs/dirs'&&new URL(req.url()).searchParams.get('path')==='/fixture/old',{timeout:10000});
  await Promise.all([cwd.fill('/fixture/old'),oldRead]);
  await cwd.fill('/fixture/current');
  await form.getByText('current-folder',{exact:true}).waitFor();
  const oldResponse=createPage.waitForResponse(res=>new URL(res.url()).pathname==='/api/fs/dirs'&&new URL(res.url()).searchParams.get('path')==='/fixture/old',{timeout:10000});
  releaseOldCwd();await oldResponse;
  await createPage.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
  const folders={old:await form.getByText('old-folder',{exact:true}).count(),current:await form.getByText('current-folder',{exact:true}).count()};
  const first=createPage.waitForRequest(req=>req.method()==='POST'&&new URL(req.url()).pathname==='/api/fleet/create',{timeout:10000});
  await Promise.all([submit.evaluate(button=>{button.click();button.click();}),first]);
  await createPage.waitForFunction(()=>document.querySelector('.composer-create-submit')?.disabled===true);
  releaseCreate();
  await createPage.waitForFunction(id=>document.querySelector('.chat-pane')?.dataset.nativeSessionId===id,created.id);
  assert.deepEqual({folders,writes:writes.length},{folders:{old:0,current:1},writes:1},'late old folder response ignored and same-tick create submitted once');
  assert.ok(writes[0].inputId);
  assert.deepEqual({...writes[0],name:undefined},{hostId,inputId:writes[0].inputId,harness:'codex',name:undefined,cwd:'/fixture/current',model:'fixture/model',serviceTier:'fast'});
  assert.deepEqual(messages.map(m=>[m.hostId,m.message,m.mode,m.humanRequested]),[[hostId,'Проверь проект','queue',true]]);
  assert.match(writes[0].name,/^codex-\d{14}-[0-9a-f]{8}$/);
  assert.ok(reads.includes('models:opencode')&&reads.includes('models:codex'));
  console.log('create session fixture: latest folder choices, one POST, original payload, exact created chat selected');
} catch(error){console.error((await createPage.locator('body').innerText()).slice(-1600));throw error;} finally {releaseOldCwd?.();releaseCreate?.();await createPage.close();}
}
await browser.close();
