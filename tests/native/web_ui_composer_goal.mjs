import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || 'playwright-core');
const root = path.resolve(process.env.BUILD_DIR || 'dist/web-static');
const origin = 'https://bezharness-goal-fixture.test';
const id = 'chatgpt::11111111-2222-4333-8444-555555555555';
const key = 'chatgpt:'+id;
const session={id,harness:'chatgpt',title:'Fixture only',cwd:'/workspace/fixture',status:'idle',messageCount:0,meta:{}};
const browser = await chromium.launch({executablePath:process.env.HERDER_FIXTURE_CHROMIUM});
for (const width of [1363,390]) {
  const page = await browser.newPage({viewport:{width,height:820}});
  page.setDefaultTimeout(4500);
  const mutations = [];
  let goal=null;
  try {
    await page.route('**/*', async route => {
      const url = new URL(route.request().url()), method = route.request().method();
      if (url.origin !== origin) return route.abort();
      if (url.pathname === '/') return route.fulfill({ contentType:'text/html', body:await fs.readFile(path.join(root,'index.html')) });
      if (url.pathname.startsWith('/assets/')) return route.fulfill({ path:path.join(root,url.pathname) });
      if (url.pathname.startsWith('/api/autopilot/goals/')) {
        if (method === 'PUT') {
          const body = route.request().postDataJSON(); mutations.push(body);
          if (body.action === 'arm') goal={armed:true,stopped:false,completed:false,goalRevision:1,controlEpoch:1,
            primaryEvents:[{eventId:'fixture',text:body.objective,refs:body.refs}],requirements:[],inputCursor:0,processedInputCursor:0};
          else if (body.action === 'stop') goal={...goal,stopped:true};
        }
        return route.fulfill({json:{available:true,goal}});
      }
      if (method !== 'GET') { mutations.push({unexpected:method+' '+url.pathname}); return route.abort(); }
      if (url.pathname.startsWith('/api/sessions/') && url.pathname.endsWith('/details')) return route.fulfill({json:{session,messages:[]}});
      return route.fulfill({json:{sessions:[session],total:1,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
    });
    await page.goto(origin+'/#/session/'+encodeURIComponent(key));
    const message = page.locator('form.composer textarea').first();
    await message.waitFor({timeout:8000});
    assert.equal(await page.getByRole('region',{name:'Цель автопилота'}).count(),0);
    await message.fill('Несохранённое сообщение');
    await page.getByRole('button',{name:'Добавить',exact:true}).click();
    await page.getByRole('menuitem',{name:/Цель/}).click();
    const card = page.getByRole('region',{name:'Цель автопилота'});
    const objective = card.getByRole('textbox',{name:'Текст цели'});
    await objective.waitFor();
    assert.equal(await message.inputValue(),'Несохранённое сообщение');
    assert.equal(await card.getByText('Файлы для проверки (необязательно)').isVisible(),false);
    await card.getByRole('button',{name:'Закрыть черновик цели'}).click();
    assert.equal(await card.count(),0);
    assert.deepEqual(mutations,[]);
    const seed='Починить синтетические тесты\nи сохранить совместимость';
    await message.fill('/goal '+seed);
    await message.press('Enter');
    await objective.waitFor();
    assert.equal(await objective.inputValue(),seed);
    assert.equal(await message.inputValue(),'');
    assert.deepEqual(mutations,[]);
    await card.getByRole('button',{name:'Поставить цель'}).click();
    const summary=card.getByRole('button',{name:/Починить синтетические тесты/});
    await summary.waitFor();
    assert.equal(await summary.getAttribute('aria-expanded'),'false');
    assert.equal(mutations.length,1);
    assert.equal(mutations[0].action,'arm');
    assert.equal(mutations[0].objective,seed);
    assert.deepEqual(mutations[0].refs,[]);
    const above = await page.evaluate(()=>document.querySelector('.composer-goal').getBoundingClientRect().bottom<=document.querySelector('form.composer').getBoundingClientRect().top);
    assert.equal(above,true);
    await summary.click();
    assert.equal(await summary.getAttribute('aria-expanded'),'true');
    assert.equal(await card.getByText(seed,{exact:false}).count() >= 1,true);
    const stop=card.getByRole('button',{name:'Снять активную цель'});
    page.once('dialog',async dialog=>dialog.dismiss());
    await stop.click();
    assert.equal(mutations.length,1);
    page.once('dialog',async dialog=>dialog.accept());
    await stop.click();
    await card.waitFor({state:'hidden',timeout:5000});
    assert.deepEqual(mutations.map(m=>m.action),['arm','stop']);
    assert.equal(await message.isVisible(),true);
    console.log(width+'px: + and /goal, draft safety, compact placement, explicit arm and stop');
  } catch(error) { console.error((await page.locator('body').innerText()).slice(-900)); throw error; } finally { await page.close(); }
}
await browser.close();
