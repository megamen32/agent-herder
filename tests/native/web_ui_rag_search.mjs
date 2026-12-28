import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || 'playwright-core');
const root = path.resolve(process.env.BUILD_DIR || 'dist/web-static');
const origin = 'https://bezharness-inspector-fixture.test';
const browser = await chromium.launch({executablePath:process.env.HERDER_FIXTURE_CHROMIUM});
try {
  // Existing indexed conversation search remains available; manual index actions were never implemented.
  const retiredRagSettingsActions=[];
  for(const enabled of [true,false]){
    const ragPage=await browser.newPage({viewport:{width:1363,height:820}});
    ragPage.setDefaultTimeout(8000);
    try {
      const indexCalls=[],settingsCalls=[],searches=[];
      const settings={enabled,qwenActivation:enabled,backgroundIndexing:enabled,harnesses:{codex:true,zcode:true,opencode:true},model:'fixture-model',dimensions:1024,run:{status:enabled?'complete':'paused',indexed:5,processed:2}};
      await ragPage.route('**/*',async route=>{
        const url=new URL(route.request().url()),method=route.request().method();
        if(url.origin!==origin)return route.abort();
        if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
        if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
        if(url.pathname==='/api/rag/index'){indexCalls.push(method);return route.fulfill({status:503,json:{error:'owner_capability_unavailable'}});}
        if(url.pathname==='/api/rag/settings'){settingsCalls.push(method);return method==='GET'?route.fulfill({json:settings}):route.fulfill({status:405,json:{error:'method not allowed'}});}
        if(url.pathname==='/api/rag/search/stream'&&method==='POST'){
          const input=route.request().postDataJSON();searches.push(input);
          if(input.query==='http-refusal')return route.fulfill({status:403,json:{error:'Synthetic HTTP refusal'}});
          const hit={harness:'codex',session_id:'fixture-session',message_id:'fixture-message',role:'user',title:'Synthetic result',directory:'/fixture',project:'/fixture',timestamp:'2026-01-01T00:00:00Z',score:1,text:'Exact synthetic result'};
          let events=[{type:'phase',stage:'exact'},{type:'results',source:'exact',results:[hit],elapsedMs:1},{type:'phase',stage:'semantic'},{type:'results',source:'semantic',results:[{...hit,message_id:'fixture-other',text:'Semantic synthetic result'}],elapsedMs:2},{type:'complete',exactMs:1,semanticMs:2,totalMs:3}];
          if(input.query==='truncated')events=events.slice(0,3);
          if(input.query==='semantic-error')events=[...events.slice(0,3),{type:'error',message:'Synthetic semantic stage error'},{type:'complete',exactMs:1,totalMs:2}];
          if(input.query==='exact-error')events=[events[0],{type:'error',message:'Synthetic exact stage error'},{type:'complete',totalMs:1}];
          if(input.query==='semantic-unavailable')events=[...events.slice(0,3),{type:'results',source:'exact',results:[],elapsedMs:2},{type:'error',message:'semantic: unavailable'},{type:'complete',exactMs:1,semanticMs:2,totalMs:3}];
          if(input.query==='empty-complete')events=events.map(event=>event.type==='results'?{...event,results:[]}:event);
          return route.fulfill({contentType:'text/event-stream',body:events.map(event=>'data: '+JSON.stringify(event)+'\n\n').join('')});
        }
        if(method!=='GET')return route.abort();
        return route.fulfill({json:{sessions:[],total:0,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
      });
      await ragPage.goto(origin+'/?page=search&q=fixture&harness=codex&project=%2Ffixture&from=2026-01-01&to=2026-01-02');
      const view=ragPage.getByRole('region',{name:'Расширенный поиск'});
      await view.getByText(/Векторная модель fixture-model/).waitFor();
      if(enabled){
        await view.getByText('Индекс готов · фрагментов: 5.',{exact:true}).waitFor();
        const filters=view.getByRole('group',{name:'Среды',exact:true});
        assert.equal(await filters.getByRole('checkbox').count(),3,'enabled search retains all source filters');
        assert.equal(await filters.getByRole('checkbox',{name:'Codex',exact:true}).isChecked(),true);
        assert.equal(await filters.getByRole('checkbox',{name:'ZCode',exact:true}).isChecked(),false);
        assert.equal(await filters.getByRole('checkbox',{name:'OpenCode',exact:true}).isChecked(),false);
        await view.getByRole('textbox',{name:'Что ищем?'}).fill('fixture');
        await view.getByRole('button',{name:'Найти',exact:true}).click();
        await view.getByText('Exact synthetic result',{exact:true}).waitFor();
        await view.getByText('Semantic synthetic result',{exact:true}).waitFor();
        assert.deepEqual(searches,[{query:'fixture',harnesses:['codex'],from:'2026-01-01',to:'2026-01-02',project:'/fixture',limit:20}]);
        const outcomes=[];
        for(const query of ['truncated','semantic-error','exact-error','semantic-unavailable','empty-complete','http-refusal']){
          await view.getByRole('textbox',{name:'Что ищем?'}).fill(query);
          const response=ragPage.waitForResponse(response=>response.url().endsWith('/api/rag/search/stream'));
          await view.getByRole('button',{name:'Найти',exact:true}).click();await response;
          await view.getByRole('button',{name:'Найти',exact:true}).waitFor();
          outcomes.push({query,exactHit:await view.getByText('Exact synthetic result',{exact:true}).count(),exactEmpty:await view.getByText('Точных совпадений не найдено.',{exact:true}).count(),semanticEmpty:await view.getByText('Семантических совпадений не найдено.',{exact:true}).count(),warning:(await view.getByRole('alert').allTextContents()).join('')});
        }
        console.log('RAG terminal stream outcomes',JSON.stringify(outcomes));
        assert.deepEqual(outcomes,[
          {query:'truncated',exactHit:1,exactEmpty:0,semanticEmpty:0,warning:'Результаты поиска неполные'},
          {query:'semantic-error',exactHit:1,exactEmpty:0,semanticEmpty:0,warning:'Результаты поиска неполные: Synthetic semantic stage error'},
          {query:'exact-error',exactHit:0,exactEmpty:0,semanticEmpty:0,warning:'Результаты поиска неполные: Synthetic exact stage error'},
          {query:'semantic-unavailable',exactHit:1,exactEmpty:0,semanticEmpty:0,warning:'Результаты поиска неполные: semantic: unavailable'},
          {query:'empty-complete',exactHit:0,exactEmpty:1,semanticEmpty:1,warning:''},
          {query:'http-refusal',exactHit:0,exactEmpty:0,semanticEmpty:0,warning:'Synthetic HTTP refusal'},
        ],'only acknowledged stage results may establish no matches; missing completion warns and preserves partial hits');
        const actions=await Promise.all(['Обновить индекс','Удалить индекс'].map(name=>view.getByRole('button',{name,exact:true}).count()));
        assert.deepEqual(actions,[0,0],'unavailable manual index POST/DELETE actions must not be presented');
        retiredRagSettingsActions.push(await view.getByRole('button',{name:'Приостановить',exact:true}).count());
      }else{
        await view.getByRole('heading',{name:'Семантический поиск выключен',exact:true}).waitFor();
        retiredRagSettingsActions.push(await view.getByRole('button',{name:'Включить и проиндексировать',exact:true}).count());
        assert.equal(await view.getByRole('button',{name:'Найти',exact:true}).count(),0,'disabled search stays disabled');
        assert.equal(await view.getByRole('checkbox').count(),0,'disabled RAG must not show source checkboxes without an activation action');
        assert.equal(await view.getByRole('group',{name:'Источники',exact:true}).count(),0);
        assert.deepEqual(searches,[]);
        assert.equal(await view.getByRole('button',{name:'Удалить сохранённый индекс',exact:true}).count(),0,'paused index must not offer unavailable delete');
      }
      assert.deepEqual(indexCalls,[]);
      assert.deepEqual(settingsCalls,['GET']);
      console.log('RAG fixture: '+(enabled?'enabled search and both result lanes retained, no manual index actions':'disabled state retained, no dead delete action'));
    } catch(error){console.error((await ragPage.locator('body').innerText()).slice(-2300));throw error;} finally {await ragPage.close();}
  }
  assert.deepEqual(retiredRagSettingsActions,[0,0],'read-only RAG settings must not offer unavailable pause/enable PUT actions');
} finally { await browser.close(); }
