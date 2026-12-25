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
  page.setDefaultTimeout(4500);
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
      if (url.pathname === '/api/shared-tasks') return route.fulfill({json:{tasks:[],failed:[]}});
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
    await unfinished.getByRole('heading',{name:'Начато, но не закончено'}).waitFor();
    assert.equal(new URL(unfinished.url()).search,'?page=unfinished');
    await unfinished.getByText('Незаконченной работы не нашлось.').waitFor();
    assert.equal(unfinishedReads,1);
    await unfinished.close();
    assert.equal(await message.inputValue(),'Несохранённое сообщение');
    if (supported) {
      await page.getByRole('button',{name:'Добавить',exact:true}).click();
      await page.getByRole('menuitem',{name:/^Цель/}).click();
      assert.equal(await message.inputValue(),'/goal Несохранённое сообщение');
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
await browser.close();
