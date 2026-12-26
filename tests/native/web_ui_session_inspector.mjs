import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || 'playwright-core');
const root = path.resolve(process.env.BUILD_DIR || 'dist/web-static');
const origin = 'https://bezharness-inspector-fixture.test';
const key = 'chatgpt:chatgpt::11111111-2222-4333-8444-555555555555';
const browser = await chromium.launch({executablePath:process.env.HERDER_FIXTURE_CHROMIUM});
try {
  // Expanded Codex header: the unported conversion action is retired; live controls stay.
  const convertPage=await browser.newPage({viewport:{width:1363,height:820}});
  try {
    const hostId='conversion-fixture',harness='codex',id='codex-fixture';
    const session={id,harness,hostId,title:'Codex conversion fixture',cwd:'/fixture',status:'idle',messageCount:0,meta:{}};
    const conversions=[],writes=[];
    await convertPage.route('**/*',async route=>{
      const url=new URL(route.request().url()),method=route.request().method();
      if(url.origin!==origin)return route.abort();
      if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
      if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
      if(url.pathname.endsWith('/convert')){conversions.push(method);return route.fulfill({status:501,json:{error:'conversion_not_ported'}});}
      if(method!=='GET'){writes.push([method,url.pathname]);return route.abort();}
      if(url.pathname==='/api/fleet/hosts')return route.fulfill({json:{hosts:[],complete:true,defaultHostId:hostId,scopeKey:'fixture'}});
      if(url.pathname==='/api/fleet/inventory')return route.fulfill({json:{hosts:[],pages:[],scopeKey:'fixture'}});
      if(url.pathname.endsWith('/details'))return route.fulfill({json:{session,messages:[],history:{complete:true}}});
      if(url.pathname.endsWith('/inspect'))return route.fulfill({status:503,json:{error:'fixture unavailable'}});
      if(url.pathname==='/api/session-target')return route.fulfill({json:{sessionId:id,harness,hostId,cwd:session.cwd,previous:{hostId,cwd:session.cwd},state:'unchanged'}});
      return route.fulfill({json:{sessions:[session],total:1,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
    });
    await convertPage.goto(origin+'/#/session/'+encodeURIComponent(harness+':'+id));
    const header=convertPage.locator('.chat-header');
    await header.getByRole('heading',{name:'Codex conversion fixture'}).waitFor();
    const work=header.getByRole('region',{name:'Рабочая машина'});
    await work.getByRole('button',{name:'Развернуть рабочую машину',exact:true}).click();
    await work.getByRole('combobox',{name:'Рабочая машина',exact:true}).waitFor();
    await work.getByRole('textbox',{name:'Рабочий каталог',exact:true}).waitFor();
    await work.getByRole('button',{name:'Применить',exact:true}).waitFor();
    assert.equal(await work.locator('button.work-target-settings').count(),1);
    assert.equal(await work.getByRole('button',{name:'Перевести сессию в OpenCode',exact:true}).count(),0,'unported conversion must not be presented as an action');
    assert.deepEqual(conversions,[]);assert.deepEqual(writes,[]);
    console.log('conversion fixture: expanded Codex header keeps work controls and no dead conversion action or request');
  } finally {await convertPage.close();}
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
          searches.push(route.request().postDataJSON());
          const hit={harness:'codex',session_id:'fixture-session',message_id:'fixture-message',role:'user',title:'Synthetic result',directory:'/fixture',project:'/fixture',timestamp:'2026-01-01T00:00:00Z',score:1,text:'Exact synthetic result'};
          const events=[{type:'phase',stage:'exact'},{type:'results',source:'exact',results:[hit],elapsedMs:1},{type:'phase',stage:'semantic'},{type:'results',source:'semantic',results:[{...hit,message_id:'fixture-other',text:'Semantic synthetic result'}],elapsedMs:2},{type:'complete',exactMs:1,semanticMs:2,totalMs:3}];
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
  // MiniMax inspector: native permission facts and diagnostics remain, dead policy refresh is retired.
  const miniPage=await browser.newPage({viewport:{width:1363,height:820}});
  miniPage.setDefaultTimeout(8000);
  try {
    const hostId='minimax-fixture',harness='minimax-code',id='fixture-session';
    const target={hostId,harness,sessionId:id};
    const session={id,harness,hostId,title:'MiniMax fixture',cwd:'/fixture',status:'idle',messageCount:0,meta:{}};
    const policyRequests=[],permissionReads=[],writes=[];
    await miniPage.route('**/*',async route=>{
      const url=new URL(route.request().url()),method=route.request().method();
      if(url.origin!==origin)return route.abort();
      if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
      if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
      if(url.pathname.endsWith('/herder-exec-policy')){policyRequests.push(method);return route.fulfill({status:503,json:{available:false,state:'not_attempted',error:'fixture unavailable policy'}});}
      if(method!=='GET'){writes.push([method,url.pathname]);return route.abort();}
      if(url.pathname==='/api/fleet/hosts')return route.fulfill({json:{hosts:[],complete:true,defaultHostId:hostId,scopeKey:'fixture'}});
      if(url.pathname==='/api/fleet/inventory')return route.fulfill({json:{hosts:[],pages:[],scopeKey:'fixture'}});
      if(url.pathname.endsWith('/details'))return route.fulfill({json:{session,messages:[],history:{complete:true}}});
      if(url.pathname.endsWith('/permissions')){
        permissionReads.push(url.searchParams.get('hostId'));
        return route.fulfill({json:{available:true,hostId,permissionState:{target,scope:'session',currentMode:'fixture-mode',canSetMode:false,pendingCount:2,observedAt:'2026-12-25T00:00:00Z'}}});
      }
      if(url.pathname.endsWith('/inspect'))return route.fulfill({json:{model:{native:'fixture-model'},lastAction:{label:'Synthetic diagnostic'},files:[],worktreeFiles:[],subagents:{count:0,items:[]},history:{source:'fixture',complete:true}}});
      if(url.pathname==='/api/session-target')return route.fulfill({json:{sessionId:id,harness,hostId,cwd:session.cwd,previous:{hostId,cwd:session.cwd},state:'unchanged'}});
      return route.fulfill({json:{sessions:[session],total:1,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
    });
    await miniPage.goto(origin+'/#/session/'+encodeURIComponent(harness+':'+id));
    const header=miniPage.locator('.chat-header');
    await header.getByRole('heading',{name:'MiniMax fixture'}).waitFor();
    await header.getByRole('region',{name:'Рабочая машина'}).getByRole('button',{name:'Развернуть рабочую машину',exact:true}).click();
    await header.getByRole('textbox',{name:'Рабочий каталог',exact:true}).waitFor();
    await miniPage.getByRole('button',{name:'Панель сессии',exact:true}).click();
    const inspector=miniPage.getByRole('complementary',{name:'Сводка сессии'});
    await inspector.waitFor();
    await inspector.getByText('Разрешения и диагностика',{exact:true}).click();
    const permissions=inspector.getByRole('region',{name:'Режим разрешений сессии',exact:true});
    await permissions.getByText('fixture-mode',{exact:true}).waitFor();
    await permissions.getByText('2',{exact:true}).waitFor();
    await inspector.getByText('Synthetic diagnostic',{exact:true}).waitFor();
    await permissions.getByRole('button',{name:'Обновить',exact:true}).click();
    await permissions.getByText('fixture-mode',{exact:true}).waitFor();
    assert.deepEqual(permissionReads,[hostId,hostId]);
    const obsolete=inspector.getByRole('region',{name:'Политика запусков MiniMax через BezHarness'});
    assert.equal(await obsolete.getByRole('button',{name:'Обновить',exact:true}).count(),0,'unported launch-policy refresh must not be an action');
    assert.deepEqual(policyRequests,[],'unavailable launch-policy GET must not be attempted');
    assert.deepEqual(writes,[]);
    console.log('MiniMax fixture: actual native read-only facts/refresh and diagnostics/work target retained, no dead launch-policy action or request');
  } catch(error){console.error((await miniPage.locator('body').innerText()).slice(-2200));throw error;} finally {await miniPage.close();}
  // Exact synthetic local and server-backed queue rows. Only the never-sent local row is editable.
  const queuePage=await browser.newPage({viewport:{width:1363,height:820}});
  let releaseQueueStatus;
  const verifiedQueueStatus=new Promise(resolve=>{releaseQueueStatus=resolve;});
  try {
    const hostId='queue-fixture',id='chatgpt::11111111-2222-4333-8444-555555555555',harness='chatgpt';
    const session={id,harness,hostId,title:'Queue fixture',cwd:'/fixture',status:'idle',messageCount:0,meta:{}};
    const writes=[],edits=[];
    await queuePage.addInitScript(({hostId,sessionKey})=>localStorage.setItem('agent-herder.outbox',JSON.stringify([
      {inputId:'waiting-input',sessionKey,hostId,text:'Server waiting text',mode:'queue',createdAt:Date.now(),status:'deferred',jobId:'fixture-job'},
      {inputId:'local-input',sessionKey,hostId,text:'Local unsent text',mode:'queue',createdAt:Date.now(),status:'ready'}
    ])),{hostId,sessionKey:key});
    await queuePage.route('**/*',async route=>{
      const url=new URL(route.request().url()),method=route.request().method();
      if(url.origin!==origin)return route.abort();
      if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
      if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
      if(url.pathname.includes('/message-queue/')){edits.push(method);return route.fulfill({status:503,json:{ok:false}});}
      if(url.pathname.endsWith('/message-status')){
        // An initial hydration request can be aborted when the exact host becomes verified.
        // Do not complete its synthetic JSON body across that boundary.
        await verifiedQueueStatus;
        return route.fulfill({json:{inputId:url.searchParams.get('inputId'),delivery:'deferred',job:{id:'fixture-job'}}}).catch(()=>{});
      }
      if(url.pathname.endsWith('/message')&&method==='POST'){const body=route.request().postDataJSON();writes.push(body);return route.fulfill({json:{ok:true,admitted:true,inputId:body.inputId,receipt:{outcome:'confirmed'}}});}
      if(method!=='GET')return route.abort();
      if(url.pathname==='/api/fleet/hosts')return route.fulfill({json:{hosts:[],complete:true,defaultHostId:hostId,scopeKey:'fixture'}});
      if(url.pathname==='/api/fleet/inventory')return route.fulfill({json:{hosts:[],pages:[],scopeKey:'fixture'}});
      if(url.pathname.endsWith('/details'))return route.fulfill({json:{session,messages:[],history:{complete:true}}});
      if(url.pathname==='/api/adapters')return route.fulfill({json:{adapters:[{id:harness,active:true,capabilities:{}}]}});
      return route.fulfill({json:{sessions:[session],total:1,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
    });
    await queuePage.goto(origin+'/#/session/'+encodeURIComponent(key));
    await queuePage.waitForFunction(({hostId,harness,id})=>{
      const pane=document.querySelector('.chat-pane');
      return pane?.dataset.detailsVerified==='true'&&pane.dataset.hostId===hostId&&pane.dataset.harness===harness&&pane.dataset.nativeSessionId===id;
    },{hostId,harness,id});
    const waitingRead=queuePage.waitForResponse(response=>{
      const url=new URL(response.url());
      return response.status()===200&&url.pathname.endsWith('/message-status')&&url.searchParams.get('inputId')==='waiting-input'&&url.searchParams.get('hostId')===hostId;
    },{timeout:10000});
    releaseQueueStatus();
    await waitingRead;
    await queuePage.waitForFunction(()=>JSON.parse(localStorage.getItem('agent-herder.outbox')||'[]').some(entry=>entry.inputId==='waiting-input'&&entry.status==='deferred'&&entry.note?.includes('Сообщение в очереди')));
    const row=queuePage.locator('.composer-queue-item').filter({hasText:'Server waiting text'});
    const local=queuePage.locator('.composer-queue-item').filter({hasText:'Local unsent text'});
    await row.waitFor();await local.waitFor();
    const edit='Редактировать сообщение очереди';
    assert.equal(await row.getByRole('button',{name:edit}).count(),0,'server waiting item is not editable');
    await row.getByRole('button',{name:'Подробнее о сообщении очереди'}).click();
    assert.ok((await row.innerText()).includes('Server waiting text'));
    assert.equal(await row.getByRole('button',{name:'Отменить сообщение очереди'}).count(),1,'existing cancellation is preserved');
    const composer=queuePage.locator('form.composer textarea').first();
    await composer.fill('Unrelated draft');
    await local.getByRole('button',{name:edit}).click();
    assert.equal(await composer.inputValue(),'Local unsent text');
    await composer.fill('Edited local text');
    await queuePage.getByRole('button',{name:'Сохранить сообщение очереди'}).click();
    await queuePage.waitForFunction(()=>document.querySelector('form.composer textarea')?.value==='Unrelated draft');
    await queuePage.waitForFunction(()=>JSON.parse(localStorage.getItem('agent-herder.outbox')||'[]').some(e=>e.inputId==='local-input'&&e.text==='Edited local text'&&e.status==='delivered'));
    assert.equal(writes.length,1,'local unsent edit sends once through existing message API');
    assert.equal(writes[0].inputId,'local-input');assert.equal(writes[0].message,'Edited local text');
    assert.deepEqual(edits,[],'no server queue edit or read request');
    console.log('queue edit fixture: waiting text preserved; local unsent edit sends edited text once');
  } catch(error){console.error((await queuePage.locator('body').innerText()).slice(-1800));throw error;} finally {releaseQueueStatus?.();await queuePage.close();}
  const settingsPage=await browser.newPage({viewport:{width:1363,height:820}});
  settingsPage.on("pageerror", error=>console.error(error.message));
  try {
    const calls=[];
    let record={state:'revoked',centerUrl:'https://center.fixture',purpose:'noticeplace.health-analysis',permissions:[],connectedAt:'2026-12-01T00:00:00Z',revokedAt:'2026-12-02T00:00:00Z'};
    await settingsPage.route('**/*',async route=>{
      const url=new URL(route.request().url()),method=route.request().method();
      if(url.origin!==origin)return route.abort();
      if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
      if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
      if(url.pathname==='/api/settings')return route.fulfill({json:{ok:true,etag:'fixture',records:[],profiles:[],projects:[],secrets:[],environment:{present:false,values:{}},fleetNode:{hostId:'fixture',managedKeys:[],config:null},launchPolicy:{state:'missing'},audit:[]}});
      if(url.pathname==='/api/settings/connections'){
        calls.push([method,url.pathname]);
        return route.fulfill({json:{ok:true,connection:record}});
      }
      if(url.pathname==='/api/settings/connections/revoke'){
        calls.push([method,url.pathname]);
        assert.equal(method,'POST');
        record={...record,state:'revoked',revokedAt:'2026-12-03T00:00:00Z'};
        return route.fulfill({json:{ok:true,connection:record}});
      }
      if(url.pathname==='/api/settings/audit')return route.fulfill({json:{records:[]}});
      if(url.pathname==='/api/mcp-connection')return route.fulfill({status:503,json:{available:false,error:'mcp_oauth_managed_at_edge'}});
      if(url.pathname.startsWith('/api/settings/'))return route.fulfill({status:503,json:{error:'fixture unavailable'}});
      if(url.pathname==='/api/models')return route.fulfill({json:{models:[]}});
      if(url.pathname==='/api/automation/project-launch'){
        calls.push([method,url.pathname]);
        return route.fulfill({status:503,json:{ok:false,error:'owner_capability_unavailable'}});
      }
      if(method!=='GET')return route.abort();
      return route.fulfill({json:{sessions:[],total:0,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[],records:[]}});
    });
    await settingsPage.goto(origin+'/?page=settings');
    const section=settingsPage.getByRole('region',{name:'Подключение к центру уведомлений'});
    const button=section.getByRole('button',{name:/Проверить (сохранённую запись|отзыв)/});
    await button.waitFor({timeout:8000});
    await section.getByRole('textbox',{name:'Адрес центра уведомлений'}).fill('https://unsaved.fixture');
    await button.click();
    await settingsPage.waitForFunction(()=>[...document.querySelectorAll('button')].some(b=>/Проверить (сохранённую запись|отзыв)/.test(b.textContent)&&!b.disabled));
    assert.deepEqual(calls,[['GET','/api/settings/connections'],['GET','/api/settings/connections']],'repeat checks only the saved record, never launch');
    assert.equal(await section.getByRole('textbox',{name:'Адрес центра уведомлений'}).inputValue(),'https://unsaved.fixture','recheck does not overwrite unsaved draft');
    assert.ok((await section.innerText()).includes('Разрешение ключа для запуска не проверено'));
    record={...record,state:'connected',revokedAt:null};
    await button.click();
    await section.getByText(/В herder подключение записано как действующее/).waitFor();
    await section.getByRole('button',{name:'Отозвать',exact:true}).click();
    await section.getByRole('button',{name:'Точно отозвать',exact:true}).click();
    await section.getByText(/В herder сохранена запись об отзыве/).waitFor();
    assert.deepEqual(calls,[['GET','/api/settings/connections'],['GET','/api/settings/connections'],['GET','/api/settings/connections'],['POST','/api/settings/connections/revoke']], 'only explicit mocked local revoke writes; no launch probe');
    assert.ok((await section.innerText()).includes('Разрешение ключа для запуска не проверено'));
    console.log('Notice Place revocation fixture: GET-only saved-record check; actual key unknown; draft retained; one explicit local revoke');
  } catch(error){console.error((await settingsPage.locator("body").innerText()).slice(0,1800));throw error;} finally {await settingsPage.close();}
  // Recovery is still available, but the retired Herder compaction settings never request their old endpoint.
  const recoveryPage=await browser.newPage({viewport:{width:1363,height:820}});
  try {
    const compactRequests=[];
    await recoveryPage.route('**/*',async route=>{
      const url=new URL(route.request().url());
      if(url.origin!==origin)return route.abort();
      if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
      if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
      if(url.pathname==='/api/session-autocompact'){
        compactRequests.push(route.request().method());
        return route.fulfill({json:{available:false,supportedHarnesses:[],operations:[],settings:{enabled:false,harnesses:['zcode'],idleSeconds:45,maxAgeSeconds:300,minContextPercent:35,minHumanMessages:5,maxPerHour:6}}});
      }
      if(route.request().method()!=='GET')return route.abort();
      return route.fulfill({json:{sessions:[],total:0,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
    });
    await recoveryPage.goto(origin+'/?page=autocontinue');
    await recoveryPage.getByRole('heading',{name:'Восстановление сессий'}).waitFor();
    await recoveryPage.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
    assert.equal(await recoveryPage.getByRole('tab',{name:'Автокомпакт'}).count(),0,'retired settings tab is absent');
    assert.equal(await recoveryPage.locator('.compact-panel').count(),0,'retired controls never mount');
    assert.deepEqual(compactRequests,[],'no request to retired settings endpoint');
    console.log('recovery settings fixture: no retired auto-compact controls or HTTP calls');
  } finally {await recoveryPage.close();}
  // Global settings hook: exact synthetic load, held first save, failed draft retained, explicit retry only.
  const automationPage=await browser.newPage({viewport:{width:1363,height:820}});
  let releasePolicy;
  try {
    const policy={schemaVersion:1,enabled:true,harnesses:['codex'],scope:{mode:'all_ingress'},maxContinuationsPerSession:3,timeout:{mode:'hold',delayMs:60000},card:{includeUserMessage:true,includeAssistantMessage:true,includeReason:true}};
    const policyState={policy,source:'persisted',revision:'7',coverage:'fixture'};
    const runtime={version:1,enabled:true,source:'persisted',inventoryWindowHours:24,evidenceMessageCount:20,judgeModel:'fixture',autopilotJudgeModel:'fixture'};
    const policyWrites=[],runtimeWrites=[];
    let policyStarted,runtimeStarted;
    const started=new Promise(resolve=>{policyStarted=resolve;});
    const runtimeAdmitted=new Promise(resolve=>{runtimeStarted=resolve;});
    const held=new Promise(resolve=>{releasePolicy=resolve;});
    await automationPage.route('**/*',async route=>{
      const url=new URL(route.request().url()),method=route.request().method();
      if(url.origin!==origin)return route.abort();
      if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
      if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
      if(url.pathname==='/api/autopilot/policy'){
        if(method==='GET')return route.fulfill({json:policyState});
        if(method==='PUT'){
          const body=route.request().postDataJSON();policyWrites.push(body);
          if(policyWrites.length===1){policyStarted();await held;return route.fulfill({status:409,json:{error:'409 fixture conflict'}});}
          return route.fulfill({json:{...policyState,revision:'8',policy:body.policy}});
        }
      }
      if(url.pathname==='/api/session-autostart'){
        if(method==='GET')return route.fulfill({json:runtime});
        if(method==='PUT'){const body=route.request().postDataJSON();runtimeWrites.push(body);runtimeStarted();return route.fulfill({json:{...runtime,...body}});}
      }
      if(method==='GET'&&url.pathname.startsWith('/api/session-autostart/harnesses/'))return route.fulfill({json:{harness:url.pathname.split('/').at(-1),enabled:true,source:'global'}});
      if(method!=='GET')return route.abort();
      return route.fulfill({json:{sessions:[],total:0,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
    });
    await automationPage.goto(origin+'/?page=autopilot');
    const toggle=automationPage.getByRole('switch',{name:'Общий автопилот',exact:true});
    await toggle.waitFor();
    assert.equal(await toggle.getAttribute('aria-checked'),'true','loaded policy fills the visible draft');
    await toggle.click();
    assert.equal(await toggle.getAttribute('aria-checked'),'false','edit changes draft only');
    assert.deepEqual(policyWrites,[]);assert.deepEqual(runtimeWrites,[]);
    const save=automationPage.getByRole('button',{name:'Сохранить настройки автопилота',exact:true});
    const firstPolicy=automationPage.waitForRequest(req=>req.method()==='PUT'&&new URL(req.url()).pathname==='/api/autopilot/policy',{timeout:10000});
    const firstRuntime=automationPage.waitForRequest(req=>req.method()==='PUT'&&new URL(req.url()).pathname==='/api/session-autostart',{timeout:10000});
    await Promise.all([save.evaluate(button=>{button.click();button.click();}),firstPolicy,firstRuntime,started,runtimeAdmitted]);
    await automationPage.getByRole('button',{name:'Сохраняю…',exact:true}).waitFor();
    assert.equal(policyWrites.length,1,'two same-tick clicks admit one held policy write');
    assert.equal(runtimeWrites.length,1,'same click pair admits one runtime write');
    assert.deepEqual(policyWrites[0],{expectedRevision:'7',policy:{...policy,enabled:false}});
    releasePolicy();
    await automationPage.getByText('Настройки изменились в другом окне. Обновите страницу и повторите.',{exact:true}).waitFor();
    assert.equal(await toggle.getAttribute('aria-checked'),'false','failed save retains edited draft');
    assert.equal(policyWrites.length,1,'failed save is not retried automatically');
    await save.click();
    await automationPage.getByText('Настройки сохранены',{exact:true}).waitFor();
    assert.deepEqual(policyWrites,[{expectedRevision:'7',policy:{...policy,enabled:false}},{expectedRevision:'7',policy:{...policy,enabled:false}}]);
    assert.equal(runtimeWrites.length,2,'only explicit second save sends the paired runtime write');
    console.log('automation hook fixture: loaded draft; one write for same-tick clicks; refused draft retained; explicit retry only');
  } finally {releasePolicy?.();await automationPage.close();}
  // Scoped automation: two rapid edits and a delayed old-session receipt.
  const scopedPage=await browser.newPage({viewport:{width:1363,height:820}});
  let releaseScoped,releaseEnrichedB;
  try {
    const harness='chatgpt',hostId='scope-fixture';
    const a={id:'chatgpt::11111111-2222-4333-8444-555555555555',harness,hostId,title:'Scope A',cwd:'/fixture/a',status:'idle',messageCount:0,meta:{}};
    const b={...a,id:'chatgpt::11111111-2222-4333-8444-555555555556',title:'Scope B',cwd:'/fixture/b'};
    const writes=[],reads=[];
    const bDetails={...b,cwd:'/fixture/b-enriched'};
    const heldBDetails=new Promise(resolve=>{releaseEnrichedB=resolve;});
    let aEnabled=true;
    let held=new Promise(resolve=>{releaseScoped=resolve;});
    const targetKey=s=>harness+':'+s.id;
    const policyPath=pathname=>/^\/api\/(autopilot|session-autostart)\/sessions\/[^/]+\/[^/]+$/.test(pathname);
    const autopilotPath=pathname=>policyPath(pathname)&&pathname.startsWith('/api/autopilot/');
    await scopedPage.route('**/*',async route=>{
      const url=new URL(route.request().url()),method=route.request().method();
      if(url.origin!==origin)return route.abort();
      if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
      if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
      const target=decodeURIComponent(url.pathname).includes(b.id)?b:a;
      if(policyPath(url.pathname)){
        const autopilot=autopilotPath(url.pathname);
        const state={harness,sessionId:target.id,enabled:target===a&&autopilot?aEnabled:true,source:'session',cwd:target.cwd};
        if(method==='GET'){if(autopilot)reads.push(target.id);return route.fulfill({json:state});}
        writes.push({method,id:target.id,body:route.request().postDataJSON()});
        await held;
        if(autopilot&&target===a)aEnabled=false;
        return route.fulfill({json:{...state,enabled:false}});
      }
      if(method!=='GET')return route.abort();
      if(url.pathname==='/api/fleet/hosts')return route.fulfill({json:{hosts:[],complete:true,defaultHostId:hostId,scopeKey:'fixture'}});
      if(url.pathname==='/api/fleet/inventory')return route.fulfill({json:{hosts:[],pages:[],scopeKey:'fixture'}});
      if(url.pathname.endsWith('/inspect'))return route.fulfill({status:503,json:{error:'fixture unavailable'}});
      if(url.pathname.endsWith('/details')){
        if(target===b){await heldBDetails;return route.fulfill({json:{session:bDetails,messages:[],history:{complete:true}}});}
        return route.fulfill({json:{session:target,messages:[],history:{complete:true}}});
      }
      if(url.pathname==='/api/adapters')return route.fulfill({json:{adapters:[{id:harness,active:true,capabilities:{}}]}});
      return route.fulfill({json:{sessions:[a,b],total:2,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
    });
    await scopedPage.goto(origin+'/#/session/'+encodeURIComponent(targetKey(a)));
    await scopedPage.getByText('Scope A',{exact:true}).first().waitFor();
    await scopedPage.getByRole('button',{name:'Панель сессии'}).click();
    await scopedPage.locator('.inspector-pane summary').filter({hasText:'Управление и автопилот'}).click();
    const toggle=scopedPage.getByRole('switch',{name:'Автопилот для текущей сессии'});
    await toggle.waitFor();
    assert.equal(await toggle.getAttribute('aria-checked'),'true');
    const first=scopedPage.waitForRequest(req=>req.method()==='PUT'&&autopilotPath(new URL(req.url()).pathname),{timeout:10000});
    await Promise.all([toggle.evaluate(button=>{button.click();button.click();}),first]);
    await scopedPage.waitForFunction(()=>document.querySelector('[aria-label="Автопилот для текущей сессии"]')?.disabled===true);
    await scopedPage.evaluate(hash=>{location.hash=hash;},'/session/'+encodeURIComponent(targetKey(b)));
    await scopedPage.waitForFunction(()=>document.querySelector('.chat-pane')?.textContent?.includes('Scope B'));
    const panel=scopedPage.locator('.inspector-pane');
    if(!await panel.isVisible())await scopedPage.getByRole('button',{name:'Панель сессии'}).click();
    const section=panel.locator('details.inspector-section').filter({hasText:'Управление и автопилот'});
    if(!(await section.getAttribute('open')!==null))await section.locator('summary').click();
    await toggle.waitFor();
    assert.equal(await toggle.getAttribute('aria-checked'),'true');
    const responses=scopedPage.waitForResponse(res=>res.request().method()==='PUT'&&decodeURIComponent(res.url()).includes(a.id),{timeout:10000});
    const readsBeforeBSettlement=reads.length;
    releaseEnrichedB();
    await panel.locator('[title="/fixture/b-enriched"]').waitFor();
    releaseScoped();await responses;
    await scopedPage.waitForFunction(()=>document.querySelector('[aria-label="Автопилот для текущей сессии"]')?.disabled===false);
    await scopedPage.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
    assert.deepEqual({writes,visible:await toggle.getAttribute('aria-checked')},{writes:[{method:'PUT',id:a.id,body:{enabled:false,cwd:a.cwd}}],visible:'true'},'only one write for A, delayed A receipt cannot overwrite B');
    assert.equal(reads.length,readsBeforeBSettlement,'settling A while B selected does not refresh B');
    assert.equal(await toggle.getAttribute('aria-checked'),'true','metadata enrichment does not discard existing B policy');
    // Reset the synthetic server only, then revisit A before its next write commits.
    aEnabled=true;held=new Promise(resolve=>{releaseScoped=resolve;});
    const select=async session=>{
      const response=scopedPage.waitForResponse(res=>res.request().method()==='GET'&&autopilotPath(new URL(res.url()).pathname)&&decodeURIComponent(res.url()).includes(session.id),{timeout:10000});
      await scopedPage.evaluate(hash=>{location.hash=hash;},'/session/'+encodeURIComponent(targetKey(session)));
      await response;
      await scopedPage.waitForFunction(({title,id})=>{const pane=document.querySelector('.chat-pane');return pane?.textContent?.includes(title)&&pane.dataset.detailsVerified==='true'&&pane.dataset.nativeSessionId===id;},{title:session.title,id:session.id});
      if(!await panel.isVisible())await scopedPage.getByRole('button',{name:'Панель сессии'}).click();
      if(await section.getAttribute('open')===null)await section.locator('summary').click();
      await toggle.waitFor();
      await scopedPage.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
    };
    await select(a);
    assert.equal(await toggle.getAttribute('aria-checked'),'true');
    const second=scopedPage.waitForRequest(req=>req.method()==='PUT'&&autopilotPath(new URL(req.url()).pathname),{timeout:10000});
    await Promise.all([toggle.click(),second]);
    await select(b);await select(a);
    assert.equal(await toggle.getAttribute('aria-checked'),'true','revisited A GET precedes original write commit');
    const settled=scopedPage.waitForResponse(res=>res.request().method()==='PUT'&&decodeURIComponent(res.url()).includes(a.id),{timeout:10000});
    const readCount=reads.length;
    releaseScoped();await settled;
    await scopedPage.waitForFunction(()=>document.querySelector('[aria-label="Автопилот для текущей сессии"]')?.disabled===false);
    assert.deepEqual({visible:await toggle.getAttribute('aria-checked'),newReads:reads.slice(readCount),writes:writes.length},{visible:'false',newReads:[a.id],writes:2},'revisited A reads committed result once, without repeating write');
    await select(b);
    const newest=scopedPage.waitForResponse(res=>res.request().method()==='PUT'&&decodeURIComponent(res.url()).includes(b.id),{timeout:10000});
    await Promise.all([toggle.click(),newest]);
    await scopedPage.waitForFunction(()=>document.querySelector('[aria-label="Автопилот для текущей сессии"]')?.disabled===false);
    assert.deepEqual(writes.at(-1),{method:'PUT',id:b.id,body:{enabled:false,cwd:bDetails.cwd}},'next explicit write uses enriched current cwd');
    assert.equal(writes.length,3);
    console.log('session automation fixture: duplicate blocked, B metadata enrichment adds no read, revisit refresh, next write uses latest cwd');
  } catch(error){console.error((await scopedPage.locator('body').innerText()).slice(-2500));throw error;} finally {releaseScoped?.();releaseEnrichedB?.();await scopedPage.close();}
  // Statistics keeps the existing selected-period abort, polling and forced refresh contract.
  const statsPage=await browser.newPage({viewport:{width:1363,height:820}});
  let releaseOldStats;
  try {
    const statsReads=[];
    const held=new Promise(resolve=>{releaseOldStats=resolve;});
    await statsPage.route('**/*',async route=>{
      const url=new URL(route.request().url());
      if(url.origin!==origin||route.request().method()!=='GET')return route.abort();
      if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
      if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
      if(url.pathname==='/api/statistics/activity'){
        const days=url.searchParams.get('days'),force=url.searchParams.get('refresh');statsReads.push([days,force]);
        if(days==='30'){await held;return route.fulfill({status:503,json:{error:'old period'}}).catch(()=>{});}
        if(statsReads.filter(([d])=>d==='7').length===1)return route.fulfill({json:{windowDays:7,refreshing:true,sample:{sessionFiles:0},progress:{harness:'codex',processed:1,total:2}}});
        return route.fulfill({status:503,json:{error:force?'forced fixture refusal':'poll fixture refusal'}});
      }
      return route.fulfill({json:{sessions:[],total:0,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
    });
    const first=statsPage.waitForRequest(req=>new URL(req.url()).pathname==='/api/statistics/activity',{timeout:10000});
    await statsPage.goto(origin+'/?page=statistics');await first;
    await statsPage.getByRole('button',{name:'7 дн.',exact:true}).click();
    await statsPage.getByText('poll fixture refusal',{exact:true}).waitFor({timeout:10000});
    releaseOldStats();
    await statsPage.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
    assert.equal(await statsPage.getByText('old period',{exact:true}).count(),0);
    await statsPage.getByRole('button',{name:'Повторить',exact:true}).click();
    await statsPage.getByText('forced fixture refusal',{exact:true}).waitFor();
    assert.deepEqual(statsReads,[['30',null],['7',null],['7',null],['7','1']]);
    assert.equal(await statsPage.getByRole('button',{name:'7 дн.',exact:true}).getAttribute('aria-pressed'),'true');
    console.log('statistics fixture: old period aborted, current polling, explicit forced refresh only');
  } finally {releaseOldStats?.();await statsPage.close();}
  // Background operations: old refresh response cannot win and duplicate cancel must remain per-job guarded.
  const jobsPage=await browser.newPage({viewport:{width:1363,height:820}});
  let releaseOldJobs,releaseCancels;
  try {
    const rows=['job-a','job-b'].map(id=>({id,kind:'fixture',state:'running',createdAt:'2026-01-01T00:00:00Z',updatedAt:'2026-01-01T00:00:01Z',resultRef:'result:'+id}));
    const cancels=[];let reads=0;
    const heldOld=new Promise(resolve=>{releaseOldJobs=resolve;});
    const heldCancel=new Promise(resolve=>{releaseCancels=resolve;});
    await jobsPage.addInitScript(()=>{
      const streams=new Set();
      window.EventSource=class {constructor(){streams.add(this);}close(){streams.delete(this);}};
      window.emitFixtureJobs=()=>{for(const stream of streams)stream.onmessage?.({data:JSON.stringify({uri:'herder://jobs/fixture',action:'updated'})});};
    });
    await jobsPage.route('**/*',async route=>{
      const url=new URL(route.request().url()),method=route.request().method();
      if(url.origin!==origin)return route.abort();
      if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
      if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
      if(url.pathname==='/api/jobs'&&method==='GET'){
        assert.equal(url.searchParams.get('limit'),'100');
        const n=++reads;
        if(n===2){await heldOld;return route.fulfill({json:{jobs:rows.map(r=>({...r,statusMessage:'old refresh'}))}});}
        return route.fulfill({json:{jobs:rows.map(r=>({...r,statusMessage:n===1?'initial refresh':'new refresh'}))}});
      }
      if(method==='POST'&&/^\/api\/jobs\/job-[ab]\/cancel$/.test(url.pathname)){
        cancels.push({id:url.pathname.split('/')[3],body:route.request().postDataJSON()});
        await heldCancel;return route.fulfill({json:{ok:true}});
      }
      if(method!=='GET')return route.abort();
      if(url.pathname==='/api/scheduled-tasks')return route.fulfill({json:{tasks:[],errors:[]}});
      return route.fulfill({json:{sessions:[],total:0,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
    });
    await jobsPage.goto(origin+'/?page=jobs');
    await jobsPage.getByText('initial refresh',{exact:true}).first().waitFor();
    const refresh=jobsPage.getByRole('button',{name:'Обновить фоновые операции'});
    const oldRead=jobsPage.waitForRequest(req=>new URL(req.url()).pathname==='/api/jobs',{timeout:10000});
    await Promise.all([refresh.click(),oldRead]);
    await jobsPage.evaluate(()=>window.emitFixtureJobs());
    await jobsPage.getByText('new refresh',{exact:true}).first().waitFor();
    const oldResponse=jobsPage.waitForResponse(res=>new URL(res.url()).pathname==='/api/jobs',{timeout:10000});
    releaseOldJobs();await oldResponse;
    await jobsPage.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
    const visible={old:await jobsPage.getByText('old refresh',{exact:true}).count(),current:await jobsPage.getByText('new refresh',{exact:true}).count()};
    const firstA=jobsPage.waitForRequest(req=>req.method()==='POST'&&new URL(req.url()).pathname==='/api/jobs/job-a/cancel',{timeout:10000});
    const firstB=jobsPage.waitForRequest(req=>req.method()==='POST'&&new URL(req.url()).pathname==='/api/jobs/job-b/cancel',{timeout:10000});
    await Promise.all([jobsPage.locator('.jobs-list').evaluate(list=>{const buttons=list.querySelectorAll('button.danger-button');buttons[0].click();buttons[0].click();buttons[1].click();}),firstA,firstB]);
    releaseCancels();
    await jobsPage.waitForFunction(()=>[...document.querySelectorAll('.jobs-list button.danger-button')].every(button=>!button.disabled));
    await jobsPage.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
    assert.deepEqual({visible,cancels},{visible:{old:0,current:2},cancels:[{id:'job-a',body:{}},{id:'job-b',body:{}}]},'newest job refresh and exact per-job cancel admission');
    console.log('jobs fixture: newer poll retained, duplicate A suppressed, unrelated B admitted');
  } catch(error){console.error((await jobsPage.locator('body').innerText()).slice(-2000));throw error;} finally {releaseOldJobs?.();releaseCancels?.();await jobsPage.close();}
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
    const writes=[], stopReads=[], unexpected=[], renames=[];
    let renameMode="confirmed", nativeTitle="Label fixture", priorUnknown=false;
    let stopState='active', delayStop=false, releaseStop, seenStop, releaseHostB, seenHostB, settledStop;
    const heldStop=new Promise(resolve=>{releaseStop=resolve});
    const stopStarted=new Promise(resolve=>{seenStop=resolve});
    const stopSettled=new Promise(resolve=>{settledStop=resolve});
    const heldHostB=new Promise(resolve=>{releaseHostB=resolve});
    const hostBStarted=new Promise(resolve=>{seenHostB=resolve});
    const hostB='fixture-host-B';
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
          return route.fulfill({json:renameMode==='unsupported'?{target,state:'unsupported'}:{target,state:'available',title:nativeTitle,...(priorUnknown?{priorUnknown:true}:{})}});
        }
        const body=route.request().postDataJSON();renames.push(body);
        if(renameMode==='confirmed')nativeTitle=body.title;
        if(renameMode==='unknown')priorUnknown=true;
        return route.fulfill({json:{target,state:renameMode,operationId:body.operationId,previousTitle:body.expectedPriorTitle,title:body.title}});
      }
      if(url.pathname==='/api/state-separation'){
        assert.equal(method,'GET');
        const host=url.searchParams.get('hostId');assert.ok([hostId,hostB].includes(host));
        assert.equal(url.searchParams.get('harness'),'chatgpt');
        assert.equal(url.searchParams.get('sessionId'),id);
        const state=host===hostB?'inactive':stopState;
        stopReads.push([host,state]);
        if(host===hostId&&delayStop){seenStop();await heldStop;}
        const known=state!=='unknown', held=state==='active';
        await route.fulfill({json:{ok:true,dimensions:[{key:'session_stop',known,state,active:held,source:'session_context (human_stop.held)',facts:known?{held}:{}}]}}).catch(()=>{});
        if(host===hostId&&delayStop)settledStop();return;
      }
      if(url.pathname==='/api/sessions/label'){
        if(method==='GET'){
          if(url.searchParams.get('hostId')===hostB)return route.fulfill({json:{label:{}}});
          assert.equal(url.searchParams.get('hostId'),hostId);assert.equal(url.searchParams.get('sessionId'),id);
          seenRead();await delayed;return route.fulfill({json:{label:{project:'prior',goal:'stored goal'}}});
        }
        const body=route.request().postDataJSON();writes.push(body);
        return route.fulfill({json:{ok:true,renamed:false,label:{project:body.project,goal:'stored goal'}}});
      }
      if(method!=='GET'){unexpected.push([method,url.pathname]);return route.abort();}
      if(url.pathname==='/api/fleet/hosts')return route.fulfill({json:{hosts:[],complete:true,defaultHostId:hostId,scopeKey:'fixture'}});
      if(url.pathname==='/api/fleet/inventory')return route.fulfill({json:{hosts:[],pages:[],scopeKey:'fixture'}});
      if(url.pathname.endsWith('/inspect'))return route.fulfill({status:503,json:{error:'fixture unavailable'}});
      if(url.pathname.startsWith('/api/sessions/')&&url.pathname.endsWith('/details')){
        if(url.searchParams.get('runtimeHostId')===hostB){seenHostB();await heldHostB;return route.fulfill({json:{session:{...session,hostId:hostB,title:'Same native ID host B'},messages:[]}});}
        return route.fulfill({json:{session,messages:[]}});
      }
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
    assert.equal(renames[0].priorUnknownAcknowledged,false);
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
    assert.equal(await rename.getByRole('button',{name:'Переименовать сессию',exact:true}).count(),0);
    await rename.getByRole('button',{name:'Подготовить переименование'}).waitFor();
    renameMode='confirmed';nativeTitle='Current native title';
    await rename.getByRole('button',{name:'Подготовить переименование'}).click();
    await rename.getByText('Current native title',{exact:true}).waitFor();
    await rename.getByText(/Предыдущий исход неизвестен.*поздн/).waitFor();
    assert.equal(renames.length,2,'preview does not retry or automatically rename');
    await rename.getByLabel('Новое нативное имя',{exact:true}).fill('Third explicit title');
    await rename.getByRole('button',{name:'Переименовать сессию',exact:true}).click();
    await rename.getByText('Нативное имя подтверждено: «Third explicit title»').waitFor();
    assert.equal(renames.length,3);
    assert.equal(renames[2].expectedPriorTitle,'Current native title');
    assert.notEqual(renames[2].operationId,renames[1].operationId);
    assert.equal(renames[1].priorUnknownAcknowledged,false);
    assert.equal(renames[2].priorUnknownAcknowledged,true,'explicit warned action acknowledges delayed previous risk');
    console.log('native rename fixture: saved-label-only proposal, one explicit confirmed write, unsupported and uncertain fences');
    const stop=page.getByRole('region',{name:'Явная остановка сессии'});
    await stop.waitFor({timeout:3000});
    assert.equal(stopReads.length,0,'opening inspector never automatically probes the global diagnostic');
    await stop.getByRole('button',{name:'Проверить остановку'}).click();
    await stop.getByText('Остановка действует',{exact:true}).waitFor();
    stopState='inactive';
    await stop.getByRole('button',{name:'Проверить остановку'}).click();
    await stop.getByText('Остановка не действует',{exact:true}).waitFor();
    stopState='unknown';
    await stop.getByRole('button',{name:'Проверить остановку'}).click();
    await stop.getByText('Состояние неизвестно',{exact:true}).waitFor();
    assert.deepEqual(stopReads,[[hostId,'active'],[hostId,'inactive'],[hostId,'unknown']]);
    delayStop=true;stopState='active';
    await stop.getByRole('button',{name:'Проверить остановку'}).click();
    await stopStarted;
    await page.evaluate(hash=>{location.hash=hash},'#/session/'+encodeURIComponent(key)+'?hostId='+encodeURIComponent(hostB));
    await hostBStarted;
    assert.equal(stopReads.length,4,'unverified B must not read');
    releaseHostB();
    await page.getByText('Same native ID host B',{exact:true}).first().waitFor();
    const check=stop.getByRole('button',{name:'Проверить остановку'});
    await page.waitForFunction(()=>[...document.querySelectorAll('button')].some(b=>b.textContent==='Проверить остановку'&&!b.disabled));
    await check.click();
    await stop.getByText('Остановка не действует',{exact:true}).waitFor();
    releaseStop();await stopSettled;
    await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
    assert.deepEqual(stopReads,[[hostId,'active'],[hostId,'inactive'],[hostId,'unknown'],[hostId,'active'],[hostB,'inactive']]);
    assert.equal(await stop.getByText('Остановка действует',{exact:true}).count(),0,'late A cannot overwrite B');
    assert.equal(writes.length,1,'only prior label save, no Stop/resume');
    assert.deepEqual(unexpected,[],'no extra mutation');
    console.log('named HumanStop exact mock GET states and manual refresh');
    console.log('label fixture: verified host, deferred read retained typed project, one partial mock save');
  } catch(error){console.error((await page.locator("body").innerText()).slice(-1500));throw error;} finally {await page.close();}
  // No-job cancellation is not evidence that an already pending delivery never reached the agent.
  const uncertainCancelResults=[];
  for(const [status,lookup,action] of [['deferred',503,'cancel'],['pending',404,'cancel'],['deferred',200,'cancel'],['deferred',503,'steer'],['ready',503,'cancel'],['deferred',200,'known-cancel']]){
    const cancelPage=await browser.newPage({viewport:{width:1363,height:820}});
    cancelPage.setDefaultTimeout(10000);
    try {
      const hostId='cancel-fixture',harness=action==='steer'?'codex':'chatgpt',id=action==='steer'?'fixture-steer':'chatgpt::11111111-2222-4333-8444-555555555555';
      const session={id,harness,hostId,title:'Cancellation uncertainty fixture',cwd:'/fixture',status:'idle',messageCount:0,meta:{}};
      const inputId='uncertain-'+lookup,sessionKey=harness+':'+id;
      const text='May already have reached agent '+lookup;
      const writes=[],lookups=[];let cancelArmed=false;
      const known=action==='known-cancel';
      const images=action==='steer'?undefined:[{id:'a'.repeat(64),fileName:'fixture.png',mimeType:'image/png',bytes:10,url:'/api/session-images/'+'a'.repeat(64)}];
      await cancelPage.addInitScript(({hostId,sessionKey,inputId,text,status,known,images})=>{
        if(sessionStorage.getItem('cancel-seeded'))return;
        sessionStorage.setItem('cancel-seeded','1');
        localStorage.setItem('agent-herder.outbox',JSON.stringify([
          {inputId,sessionKey,hostId,text,images,mode:'queue',createdAt:Date.now(),status,...(known?{jobId:'known-job'}:{})}
        ]));
      },{hostId,sessionKey,inputId,text,status,known,images});
      await cancelPage.route('**/*',async route=>{
        const url=new URL(route.request().url()),method=route.request().method();
        if(url.origin!==origin)return route.abort();
        if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
        if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
        if(url.pathname.endsWith('/message-status')){
          assert.equal(method,'GET');assert.equal(url.searchParams.get('inputId'),inputId);assert.equal(url.searchParams.get('hostId'),hostId);
          const code=cancelArmed?lookup:200;lookups.push({cancelArmed,code});
          const receipt={inputId,...(status==='deferred'?{delivery:'deferred'}:{pending:true}),...(known?{job:{id:'known-job',state:'waiting'}}:{})};
          return route.fulfill({status:code,json:code===200?receipt:{error:'synthetic receipt unavailable'}});
        }
        if(known&&url.pathname==='/api/jobs/known-job/cancel'&&method==='POST'){writes.push([method,url.pathname]);return route.fulfill({json:{ok:true}});}
        if(known&&url.pathname==='/api/jobs/known-job'&&method==='GET'){lookups.push({known:true});return route.fulfill({json:{job:{id:'known-job',state:'cancelled',result:{notSubmitted:true}}}});}
        if(method!=='GET'){writes.push([method,url.pathname]);return route.abort();}
        if(url.pathname==='/api/fleet/hosts')return route.fulfill({json:{hosts:[],complete:true,defaultHostId:hostId,scopeKey:'fixture'}});
        if(url.pathname==='/api/fleet/inventory')return route.fulfill({json:{hosts:[],pages:[],scopeKey:'fixture'}});
        if(url.pathname.endsWith('/details'))return route.fulfill({json:{session,messages:[],history:{complete:true}}});
        if(url.pathname==='/api/adapters')return route.fulfill({json:{adapters:[{id:harness,active:true,capabilities:{}}]}});
        return route.fulfill({json:{sessions:[session],total:1,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
      });
      await cancelPage.goto(origin+'/#/session/'+encodeURIComponent(sessionKey));
      const row=cancelPage.locator('.composer-queue-item').filter({hasText:text});
      await row.waitFor();
      await row.getByRole('button',{name:'Подробнее о сообщении очереди'}).click();
      const cancel=action==='steer'?row.getByRole('button',{name:'Скорректировать',exact:true}):row.getByRole('button',{name:'Отменить сообщение очереди'});
      await cancel.waitFor();
      const receipt=cancelPage.waitForResponse(res=>res.request().method()==='GET'&&(known?new URL(res.url()).pathname==='/api/jobs/known-job':new URL(res.url()).pathname.endsWith('/message-status')),{timeout:10000});
      cancelArmed=true;
      await Promise.all([cancel.click(),receipt]);
      await cancelPage.waitForFunction(({inputId,status})=>{
        const entry=JSON.parse(localStorage.getItem('agent-herder.outbox')||'[]').find(row=>row.inputId===inputId);
        return !entry||entry.status!==status||Boolean(entry.note?.includes('Не удалось отменить очередь'));
      },{inputId,status});
      const record=await cancelPage.evaluate(inputId=>JSON.parse(localStorage.getItem('agent-herder.outbox')||'[]').find(row=>row.inputId===inputId),inputId);
      if(status==='ready'||known){
        assert.equal(record,undefined,'proven local ready or confirmed notSubmitted may be removed');
        assert.deepEqual(writes,known?[['POST','/api/jobs/known-job/cancel']]:[]);
        if(known)assert.ok(lookups.some(entry=>entry.known));
      }else{
        uncertainCancelResults.push({status,lookup,action,actual:record.status,retry:await row.getByRole('button',{name:'Повторить',exact:true}).count(),claimsNotSent:String(record.error||'').includes('Сообщение не отправлено')});
        assert.ok(lookups.some(entry=>entry.cancelArmed&&entry.code===lookup));
        assert.deepEqual(writes,[],'no delivery or cancellation POST when job identity is unavailable');
        assert.equal(record.text,text,'original text retained');
        assert.deepEqual(record.images,images,'original attachment identities retained');
        if(record.status==='unknown'){
          assert.equal(record.nonRetryable,true);
          await cancelPage.reload();
          await row.waitFor();
          const revived=await cancelPage.evaluate(inputId=>JSON.parse(localStorage.getItem('agent-herder.outbox')||'[]').find(row=>row.inputId===inputId),inputId);
          assert.equal(revived.status,'unknown');assert.equal(revived.nonRetryable,true);assert.equal(revived.text,text);assert.deepEqual(revived.images,images);
          assert.deepEqual(writes,[],'reload never repeats a delivery');
        }
      }
    } catch(error){console.error({action,status,lookup,lookups,writes},await cancelPage.evaluate(()=>localStorage.getItem("agent-herder.outbox")),await cancelPage.locator("body").innerText());throw error;} finally {await cancelPage.close();}
  }
  assert.deepEqual(uncertainCancelResults,[
    {status:'deferred',lookup:503,action:'cancel',actual:'unknown',retry:0,claimsNotSent:false},
    {status:'pending',lookup:404,action:'cancel',actual:'unknown',retry:0,claimsNotSent:false},
    {status:'deferred',lookup:200,action:'cancel',actual:'unknown',retry:0,claimsNotSent:false},
    {status:'deferred',lookup:503,action:'steer',actual:'unknown',retry:0,claimsNotSent:false},
  ],'no job identity or receipt does not prove non-delivery');
  console.log('cancel uncertainty fixture: no repeat and retained text on missing job identity');
  // A proven local pre-submit refusal remains retryable (unlike a missing remote receipt).
  const refusedPage=await browser.newPage({viewport:{width:1363,height:820}});
  try {
    const hostId='refusal-fixture',harness='chatgpt',id='chatgpt::11111111-2222-4333-8444-555555555555';
    const session={id,harness,hostId,title:'Proven refusal fixture',cwd:'/fixture',status:'idle',messageCount:0,meta:{}};
    const writes=[];
    await refusedPage.addInitScript(()=>{
      const original=Storage.prototype.setItem;
      Storage.prototype.setItem=function(key,value){if(key==='agent-herder.outbox')throw new Error('fixture storage full');return original.call(this,key,value);};
    });
    await refusedPage.route('**/*',async route=>{
      const url=new URL(route.request().url()),method=route.request().method();
      if(url.origin!==origin)return route.abort();
      if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
      if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
      if(method!=='GET'){writes.push([method,url.pathname]);return route.abort();}
      if(url.pathname==='/api/fleet/hosts')return route.fulfill({json:{hosts:[],complete:true,defaultHostId:hostId,scopeKey:'fixture'}});
      if(url.pathname==='/api/fleet/inventory')return route.fulfill({json:{hosts:[],pages:[],scopeKey:'fixture'}});
      if(url.pathname.endsWith('/details'))return route.fulfill({json:{session,messages:[],history:{complete:true}}});
      if(url.pathname==='/api/adapters')return route.fulfill({json:{adapters:[{id:harness,active:true,capabilities:{}}]}});
      return route.fulfill({json:{sessions:[session],total:1,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
    });
    await refusedPage.goto(origin+'/#/session/'+encodeURIComponent(harness+':'+id));
    const composer=refusedPage.locator('form.composer textarea').first();
    await refusedPage.waitForFunction(id=>document.querySelector('.chat-pane')?.dataset.nativeSessionId===id,id);
    await composer.fill('Proven local refusal text');
    await refusedPage.getByRole('button',{name:'Отправить сообщение',exact:true}).click();
    const row=refusedPage.locator('.composer-queue-item').filter({hasText:'Proven local refusal text'});
    await row.waitFor();
    await row.getByRole('button',{name:'Подробнее о сообщении очереди'}).click();
    await row.getByText(/Сообщение не отправлено; освободите место/).waitFor();
    assert.equal(await row.getByRole('button',{name:'Повторить',exact:true}).count(),1,'proved local pre-send failure retains one explicit retry');
    assert.deepEqual(writes,[],'persistence refusal happened before any message POST');
    console.log('proven pre-submit refusal fixture: one visible retry, no attempted delivery');
  } finally {await refusedPage.close();}
} finally { await browser.close(); }
