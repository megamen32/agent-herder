import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || 'playwright-core');
const root = path.resolve(process.env.BUILD_DIR || 'dist/web-static');
const origin = 'https://bezharness-inspector-fixture.test';
const key = 'chatgpt:chatgpt::11111111-2222-4333-8444-555555555555';
const browser = await chromium.launch({executablePath:process.env.HERDER_FIXTURE_CHROMIUM});
try {
  for (const width of [1440, 1180, 1024, 901, 900, 390, 314]) {
    const page = await browser.newPage({viewport:{width,height:820}});
    try {
      // Existing browsers may have saved the old open-by-default preference.
      await page.addInitScript(() => localStorage.setItem('agent-herder.layout', JSON.stringify({
        chatListOpen:true, inspectorOpen:true, headerOpen:false, listFilter:'all',
      })));
      await page.route('**/*', async route => {
        const url = new URL(route.request().url());
        if (url.origin !== origin || route.request().method() !== 'GET') return route.abort();
        if (url.pathname === '/') return route.fulfill({ contentType:'text/html', body:await fs.readFile(path.join(root,'index.html')) });
        if (url.pathname.startsWith('/assets/')) return route.fulfill({ path:path.join(root,url.pathname) });
        return route.fulfill({json:{sessions:[],total:0,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
      });
      await page.goto(origin+'/#/session/'+encodeURIComponent(key));
      const button = page.getByRole('button',{name:'Панель сессии'});
      const panel = page.getByRole('complementary',{name:'Сводка сессии'});
      await button.waitFor({timeout:8000});
      assert.equal(await panel.count(),0,'opening a direct session never auto-opens the inspector');
      await button.click();
      await panel.waitFor({timeout:5000});
      const layout = await page.evaluate(() => {
        const pane=document.querySelector('.inspector-pane'), chat=document.querySelector('.chat-pane');
        const a=pane.getBoundingClientRect(), b=chat.getBoundingClientRect();
        return {position:getComputedStyle(pane).position, pointer:getComputedStyle(chat).pointerEvents,
          panelLeft:a.left,panelWidth:a.width,chatRight:b.right,chatWidth:b.width,
          chatDisplay:getComputedStyle(chat).display,documentWidth:document.documentElement.scrollWidth,
          scrim:!!document.querySelector('.inspector-scrim')};
      });
      assert.equal(layout.position,'static');
      assert.equal(layout.scrim,false);
      assert.ok(layout.documentWidth <= width+1,JSON.stringify(layout));
      if (width > 900) {
        assert.ok(layout.chatWidth >= 280 && layout.panelWidth >= 240 && layout.chatRight <= layout.panelLeft+1,JSON.stringify(layout));
        assert.notEqual(layout.pointer,'none');
        assert.equal(await button.isVisible(),true);
      } else {
        assert.equal(layout.chatDisplay,'none','narrow screens show a separate view, not a layer over chat');
        assert.ok(layout.panelWidth >= width-4,JSON.stringify(layout));
      }
      await page.getByRole('button',{name:'Закрыть сводку сессии'}).click();
      await button.waitFor({timeout:5000});
      assert.equal(await panel.count(),0);
      console.log(width+'px: '+JSON.stringify(layout));
    } finally { await page.close(); }
  }
  // Label editor uses only mock HTTP: deferred read must not erase a typed draft.
  const page=await browser.newPage({viewport:{width:1363,height:820}});
  try {
    const hostId='fixture-host', id='chatgpt::11111111-2222-4333-8444-555555555555';
    const session={id,harness:'chatgpt',hostId,title:'Label fixture',cwd:'/fixture',status:'idle',messageCount:0,meta:{}};
    let releaseRead, seenRead;
    const delayed=new Promise(resolve=>{releaseRead=resolve});
    const readStarted=new Promise(resolve=>{seenRead=resolve});
    const writes=[], renames=[];
    let renameMode="confirmed", nativeTitle="Label fixture";
    await page.route('**/*',async route=>{
      const url=new URL(route.request().url()),method=route.request().method();
      if(url.origin!==origin)return route.abort();
      if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
      if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
      if(url.pathname.endsWith('/rename')){
        assert.equal(url.pathname,'/api/sessions/chatgpt/'+encodeURIComponent(id)+'/rename');
        const target={hostId,harness:'chatgpt',sessionId:id};
        if(method==='GET'){
          assert.equal(url.searchParams.get('hostId'),hostId);
          return route.fulfill({json:renameMode==='unsupported'?{target,state:'unsupported'}:{target,state:'available',title:nativeTitle}});
        }
        const body=route.request().postDataJSON();renames.push(body);
        if(renameMode==='confirmed')nativeTitle=body.title;
        return route.fulfill({json:{target,state:renameMode,operationId:body.operationId,previousTitle:body.expectedPriorTitle,title:body.title}});
      }
      if(url.pathname==='/api/sessions/label'){
        if(method==='GET'){
          assert.equal(url.searchParams.get('hostId'),hostId);assert.equal(url.searchParams.get('sessionId'),id);
          seenRead();await delayed;return route.fulfill({json:{label:{project:'prior',goal:'stored goal'}}});
        }
        const body=route.request().postDataJSON();writes.push(body);
        return route.fulfill({json:{ok:true,renamed:false,label:{project:body.project,goal:'stored goal'}}});
      }
      if(method!=='GET')return route.abort();
      if(url.pathname==='/api/fleet/hosts')return route.fulfill({json:{hosts:[],complete:true,defaultHostId:hostId,scopeKey:'fixture'}});
      if(url.pathname==='/api/fleet/inventory')return route.fulfill({json:{hosts:[],pages:[],scopeKey:'fixture'}});
      if(url.pathname.endsWith('/inspect'))return route.fulfill({status:503,json:{error:'fixture unavailable'}});
      if(url.pathname.startsWith('/api/sessions/')&&url.pathname.endsWith('/details'))return route.fulfill({json:{session,messages:[]}});
      return route.fulfill({json:{sessions:[session],total:1,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
    });
    await page.goto(origin+'/#/session/'+encodeURIComponent(key));
    await page.getByRole('button',{name:'Панель сессии'}).click();
    const labels=page.locator('.session-metadata');
    await labels.waitFor({timeout:8000});
    await readStarted;
    await labels.getByLabel('Проект',{exact:true}).fill('typed draft');
    releaseRead();
    await page.waitForFunction(()=>document.querySelector('.session-metadata input[placeholder="цель"]')?.value==='stored goal');
    assert.equal(await labels.getByLabel('Проект',{exact:true}).inputValue(),'typed draft');
    await labels.getByRole('button',{name:'Сохранить',exact:true}).click();
    await labels.getByText(/Метка сохранена/).waitFor();
    assert.deepEqual(writes,[{sessionId:id,harness:'chatgpt',hostId,project:'typed draft'}]);
    assert.equal(renames.length,0,'ordinary label Save must never rename');
    const rename=page.getByRole('region',{name:'Нативное имя сессии'});
    await rename.waitFor({timeout:3000});
    await rename.getByRole('button',{name:'Подготовить переименование'}).click();
    await rename.getByText('Label fixture',{exact:true}).waitFor();
    const proposed=rename.getByLabel('Новое нативное имя',{exact:true});
    assert.match(await proposed.inputValue(),/typed draft/);
    await proposed.fill('Explicit new title');
    assert.equal(renames.length,0);
    await rename.getByRole('button',{name:'Переименовать сессию',exact:true}).click();
    await rename.getByText('Нативное имя подтверждено: «Explicit new title»').waitFor();
    assert.equal(renames.length,1);
    assert.equal(renames[0].hostId,hostId);
    assert.equal(renames[0].expectedPriorTitle,'Label fixture');
    assert.equal(renames[0].title,'Explicit new title');
    assert.match(renames[0].operationId,/^[a-f0-9-]{36}$/);
    renameMode='unsupported';
    await rename.getByRole('button',{name:'Подготовить переименование'}).click();
    await rename.getByText(/Нативное переименование недоступно/).waitFor();
    assert.equal(await rename.getByRole('button',{name:'Переименовать сессию',exact:true}).count(),0);
    renameMode='unknown';
    await rename.getByRole('button',{name:'Подготовить переименование'}).click();
    await rename.getByText('Explicit new title',{exact:true}).waitFor();
    await rename.getByLabel('Новое нативное имя',{exact:true}).fill('Second explicit title');
    await rename.getByRole('button',{name:'Переименовать сессию',exact:true}).click();
    await rename.getByText(/Исход переименования неизвестен/).waitFor();
    assert.equal(renames.length,2);
    assert.equal(await rename.getByRole('button',{name:'Подготовить переименование'}).count(),0);
    assert.equal(await rename.getByRole('button',{name:'Переименовать сессию',exact:true}).count(),0);
    console.log('native rename fixture: saved-label-only proposal, one explicit confirmed write, unsupported and uncertain fences');
    console.log('label fixture: verified host, deferred read retained typed project, one partial mock save');
  } catch(error){console.error((await page.locator("body").innerText()).slice(-1500));throw error;} finally {await page.close();}
} finally { await browser.close(); }
