import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || 'playwright-core');
const root = path.resolve(process.env.BUILD_DIR || 'dist/web-static');
const origin = 'https://bezharness-inspector-fixture.test';
const browser = await chromium.launch({executablePath:process.env.HERDER_FIXTURE_CHROMIUM});
try {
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
    await statsPage.getByRole('button',{name:'7 дней',exact:true}).click();
    await statsPage.getByText('poll fixture refusal',{exact:true}).waitFor({timeout:10000});
    releaseOldStats();
    await statsPage.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
    assert.equal(await statsPage.getByText('old period',{exact:true}).count(),0);
    await statsPage.getByRole('button',{name:'Обновить',exact:true}).click();
    await statsPage.getByText('forced fixture refusal',{exact:true}).waitFor();
    assert.deepEqual(statsReads,[['30',null],['7',null],['7',null],['7','1']]);
    assert.equal(await statsPage.getByRole('button',{name:'7 дней',exact:true}).getAttribute('aria-pressed'),'true');
    console.log('statistics fixture: old period aborted, current polling, explicit forced refresh only');
  } finally {releaseOldStats?.();await statsPage.close();}
  // The page draws the very answer the Rust count gives (activity_statistics/tests.rs writes this file).
  const counted=JSON.parse(await fs.readFile(new URL('../fixtures/activity-statistics.json',import.meta.url),'utf8'));
  const drawnPage=await browser.newPage({viewport:{width:1363,height:820}});
  try {
    const broken=[];drawnPage.on('pageerror',error=>broken.push(error.message));
    let refreshed=false;
    await drawnPage.route('**/*',async route=>{
      const url=new URL(route.request().url());
      if(url.origin!==origin||route.request().method()!=='GET')return route.abort();
      if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
      if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
      if(url.pathname==='/api/statistics/activity'){
        refreshed||=url.searchParams.get('refresh')==='1';
        return route.fulfill({json:refreshed?{...counted,refreshing:false,refreshError:'диск полон'}:{...counted,refreshing:false}});
      }
      return route.fulfill({json:{sessions:[],total:0,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
    });
    await drawnPage.goto(origin+'/?page=statistics');
    const card=name=>drawnPage.locator('.statistics-tiles article').filter({hasText:name}).locator('strong').innerText();
    await drawnPage.getByRole('heading',{name:'Статистика',exact:true}).waitFor({timeout:10000});
    assert.equal(await card('Чаты'),String(counted.deep.sessions));
    assert.equal(await card('Изменения файлов'),String(counted.sample.pathWriteEvents));
    assert.deepEqual(await drawnPage.locator('.model-bars .ranked-row b').allInnerTexts(),['GPT Luna','GLM 5.4','GPT Astra'],'model names as people read them, as on the settings page');
    assert.equal(await drawnPage.locator('.page-statistics .notice.bad').count(),0,'whole sources give no warning');
    await drawnPage.getByRole('button',{name:'ZCode',exact:true}).click();
    assert.equal(await card('Чаты'),'1');
    await drawnPage.getByRole('button',{name:'Обновить',exact:true}).click();
    await drawnPage.getByText('Обновить не удалось: диск полон. Показан расчёт от',{exact:false}).waitFor();
    assert.deepEqual(broken,[]);
    console.log('statistics fixture: counted numbers drawn per harness, a failed refresh names the age of the numbers');
  } finally {await drawnPage.close();}
  // Background operations: old refresh response cannot win and duplicate cancel must remain per-job guarded.
  const jobsPage=await browser.newPage({viewport:{width:1363,height:820}});
  let releaseOldJobs,releaseCancels,releaseParallelFailures;
  try {
    const rows=['job-a','job-b'].map(id=>({id,kind:'fixture',state:'running',createdAt:'2026-01-01T00:00:00Z',updatedAt:'2026-01-01T00:00:01Z',resultRef:'result:'+id}));
    const cancels=[],pageErrors=[];let reads=0,failMode,readFailure=false;
    jobsPage.on('pageerror',error=>pageErrors.push(error.message));
    const heldOld=new Promise(resolve=>{releaseOldJobs=resolve;});
    const heldCancel=new Promise(resolve=>{releaseCancels=resolve;});
    const heldFailures=new Promise(resolve=>{releaseParallelFailures=resolve;});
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
        if(readFailure)return route.fulfill({status:503,json:{error:'fixture list read failed'}});
        if(n===2){await heldOld;return route.fulfill({json:{jobs:rows.map(r=>({...r,statusMessage:'old refresh'}))}});}
        return route.fulfill({json:{jobs:rows.map(r=>({...r,statusMessage:n===1?'initial refresh':'new refresh'}))}});
      }
      if(method==='POST'&&/^\/api\/jobs\/job-[ab]\/cancel$/.test(url.pathname)){
        cancels.push({id:url.pathname.split('/')[3],body:route.request().postDataJSON()});
        await heldCancel;
        if(failMode==='parallel'){await heldFailures;return url.pathname.includes('/job-a/')?route.fulfill({status:503,json:{error:'parallel A refusal'}}):route.abort();}
        if(failMode==='http')return route.fulfill({status:503,json:{error:'fixture cancel refusal'}});
        if(failMode==='network')return route.abort();
        return route.fulfill({json:{ok:true}});
      }
      if(method!=='GET')return route.abort();
      if(url.pathname==='/api/scheduled-tasks')return route.fulfill({json:{tasks:[],errors:[]}});
      return route.fulfill({json:{sessions:[],total:0,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
    });
    await jobsPage.goto(origin+'/?page=jobs');
    await jobsPage.getByText('initial refresh',{exact:true}).first().waitFor();
    const refresh=jobsPage.getByRole('button',{name:'Обновить фоновые задачи'});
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
    await Promise.all([jobsPage.locator('.jobs-list').evaluate(list=>{const buttons=list.querySelectorAll('button.btn.danger');buttons[0].click();buttons[0].click();buttons[1].click();}),firstA,firstB]);
    releaseCancels();
    await jobsPage.waitForFunction(()=>[...document.querySelectorAll('.jobs-list button.danger-button')].every(button=>!button.disabled));
    await jobsPage.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
    assert.deepEqual({visible,cancels},{visible:{old:0,current:2},cancels:[{id:'job-a',body:{}},{id:'job-b',body:{}}]},'newest job refresh and exact per-job cancel admission');
    console.log('jobs fixture: newer poll retained, duplicate A suppressed, unrelated B admitted');
    const failed=[];
    const warnings=()=>jobsPage.locator('.background-jobs-panel .statistics-warning').allTextContents().then(lines=>lines.join(' '));
    const settle=async()=>{
      await jobsPage.waitForFunction(()=>[...document.querySelectorAll('.jobs-list button.btn.danger')].every(button=>!button.disabled));
      await jobsPage.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
    };
    for(const [mode,id] of [['http','job-a'],['network','job-b']]){
      failMode=mode;
      const beforeReads=reads,beforeCancels=cancels.length,beforeErrors=pageErrors.length;
      const requestPath='/api/jobs/'+id+'/cancel';
      const settled=mode==='http'
        ? jobsPage.waitForResponse(res=>res.request().method()==='POST'&&new URL(res.url()).pathname===requestPath,{timeout:10000})
        : jobsPage.waitForEvent('requestfailed',{predicate:req=>req.method()==='POST'&&new URL(req.url()).pathname===requestPath,timeout:10000});
      const button=jobsPage.locator('.job-card').nth(id==='job-a'?0:1).getByRole('button',{name:'Остановить',exact:true});
      await Promise.all([button.click(),settled]);await settle();
      const warning=await warnings();
      failed.push({mode,reloads:reads-beforeReads,posts:cancels.length-beforeCancels,unknown:warning.includes(id)&&warning.includes('Исход неизвестен'),detail:mode==='http'?warning.includes('fixture cancel refusal'):Boolean(warning),unhandled:pageErrors.length-beforeErrors});
    }
    failMode='parallel';
    const parallelStart=cancels.length,parallelReads=reads;
    const parallelA=jobsPage.waitForRequest(req=>req.method()==='POST'&&new URL(req.url()).pathname==='/api/jobs/job-a/cancel',{timeout:10000});
    const parallelB=jobsPage.waitForRequest(req=>req.method()==='POST'&&new URL(req.url()).pathname==='/api/jobs/job-b/cancel',{timeout:10000});
    await Promise.all([jobsPage.locator('.jobs-list').evaluate(list=>{const buttons=list.querySelectorAll('button.btn.danger');buttons[0].click();buttons[0].click();buttons[1].click();}),parallelA,parallelB]);
    releaseParallelFailures();await settle();
    const both=await warnings();
    const observed={a:both.includes('job-a')&&both.includes('parallel A refusal'),b:both.includes('job-b'),posts:cancels.slice(parallelStart).map(item=>item.id).sort(),reloads:reads-parallelReads};
    failMode=undefined;
    const successStart=cancels.length,successReads=reads;
    const success=jobsPage.waitForResponse(res=>res.request().method()==='POST'&&new URL(res.url()).pathname==='/api/jobs/job-a/cancel',{timeout:10000});
    await Promise.all([jobsPage.locator('.job-card').nth(0).getByRole('button',{name:'Остановить',exact:true}).click(),success]);await settle();
    const remaining=await warnings();
    assert.deepEqual({failed,observed,remaining:{a:remaining.includes('job-a'),b:remaining.includes('job-b'),posts:cancels.slice(successStart).map(item=>item.id),reloads:reads-successReads}},{
      failed:[{mode:'http',reloads:1,posts:1,unknown:true,detail:true,unhandled:0},{mode:'network',reloads:1,posts:1,unknown:true,detail:true,unhandled:0}],
      observed:{a:true,b:true,posts:['job-a','job-b'],reloads:2},
      remaining:{a:false,b:true,posts:['job-a'],reloads:1}
    },'failed cancellation reconciles once, no automatic repeat, and exact per-job warnings survive independent attempts');
    console.log('jobs cancellation fixture: HTTP/network unknown, one reload each, both independent warnings retained, explicit A success clears only A');
    failMode='parallel';
    const repeatStart=cancels.length,repeatReads=reads;
    const againA=jobsPage.waitForRequest(req=>req.method()==='POST'&&new URL(req.url()).pathname==='/api/jobs/job-a/cancel',{timeout:10000});
    const againB=jobsPage.waitForRequest(req=>req.method()==='POST'&&new URL(req.url()).pathname==='/api/jobs/job-b/cancel',{timeout:10000});
    await Promise.all([jobsPage.locator('.jobs-list').evaluate(list=>{const buttons=list.querySelectorAll('button.btn.danger');buttons[0].click();buttons[1].click();}),againA,againB]);await settle();
    const activeWarnings=await warnings();
    const pending={a:activeWarnings.includes('job-a'),b:activeWarnings.includes('job-b'),prefixed:activeWarnings.includes('Не удалось обновить задачи:'),posts:cancels.slice(repeatStart).map(item=>item.id).sort(),reloads:reads-repeatReads};
    rows[0].state='completed';
    const beforeTerminal=reads,beforeWrites=cancels.length;
    await refresh.click();
    const completed=jobsPage.locator('.scheduled-history');
    await completed.getByText('Выполнено · 1',{exact:true}).waitFor();
    await completed.locator('summary').click();
    await completed.getByText('new refresh',{exact:true}).waitFor();
    const terminalWarnings=await warnings();
    const terminal={a:terminalWarnings.includes('job-a'),b:terminalWarnings.includes('job-b'),prefixed:terminalWarnings.includes('Не удалось обновить задачи:'),reads:reads-beforeTerminal,writes:cancels.length-beforeWrites};
    readFailure=true;
    await refresh.click();
    await jobsPage.getByText(/fixture list read failed/).waitFor();
    const readWarnings=await jobsPage.locator('.background-jobs-panel .statistics-warning').allTextContents();
    assert.deepEqual({pending,terminal,read:{list:readWarnings.some(line=>line.includes('Не удалось обновить задачи: fixture list read failed')),b:readWarnings.some(line=>line.includes('job-b')&&!line.includes('Не удалось обновить задачи:')),a:readWarnings.some(line=>line.includes('job-a')),writes:cancels.length-beforeWrites}},{
      pending:{a:true,b:true,prefixed:false,posts:['job-a','job-b'],reloads:2},
      terminal:{a:false,b:true,prefixed:false,reads:1,writes:0},
      read:{list:true,b:true,a:false,writes:0}
    },'terminal exact A hides only its warning; active B remains separate from actual read failure');
    console.log('jobs terminal fixture: A terminal warning hidden, active B remains, read error labelled separately and no extra POST');
  } catch(error){console.error((await jobsPage.locator('body').innerText()).slice(-2000));throw error;} finally {releaseOldJobs?.();releaseCancels?.();releaseParallelFailures?.();await jobsPage.close();}
  // The reachable scheduled-task panel is read-only except for exact cancellation.
  const scheduled=[];
  for(const mode of ['receipt-read-failed','healthy','refused']){
    const page=await browser.newPage({viewport:{width:1363,height:820}});
    const task={id:'wait-rule:fixture',kind:'resume-after',state:'scheduled',harness:'codex',sessionId:'fixture-session',sessionTitle:null,project:null,requestId:null,message:'Synthetic schedule',createdAt:'2026-01-01T00:00:00Z',dueAt:'2026-01-02T00:00:00Z',lastWakeAt:null,sequence:null,reason:null,overdue:false,actions:['cancel']};
    const cancelled={...task,state:'cancelled',actions:[]};let admitted=false,reads=0;const posts=[],otherWrites=[];
    try {
      await page.route('**/*',async route=>{
        const u=new URL(route.request().url()),method=route.request().method(),p=u.pathname;
        if(u.origin!==origin)return route.abort();
        if(p==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
        if(p.startsWith('/assets/'))return route.fulfill({path:path.join(root,p)});
        if(method==='POST'&&decodeURIComponent(p)==='/api/scheduled-tasks/resume-after/'+task.id){posts.push(route.request().postDataJSON());if(mode==='refused')return route.fulfill({status:409,json:{error:'schedule_changed'}});admitted=true;return route.fulfill({json:{task:cancelled}});}
        if(method!=='GET'){otherWrites.push([method,p]);return route.abort();}
        if(p==='/api/scheduled-tasks'){reads++;if(admitted&&mode==='receipt-read-failed')return route.fulfill({status:503,json:{error:'Synthetic schedule list unavailable'}});return route.fulfill({json:{tasks:[admitted?cancelled:task],errors:[]}});}
        if(p==='/api/jobs')return route.fulfill({json:{jobs:[]}});
        return route.fulfill({json:{sessions:[],total:0,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
      });
      await page.goto(origin+'/?page=jobs');const card=page.locator('.scheduled-task-card').filter({hasText:task.id});
      await card.getByText('запланировано',{exact:true}).waitFor();await card.getByRole('button',{name:'Отменить',exact:true}).click();
      if(mode!=='healthy')await page.locator('.scheduled-tasks-error,.scheduled-tasks-warning').first().waitFor();
      if(mode!=='refused'){await page.locator('.scheduled-history > summary').click();await card.getByText('отменено',{exact:true}).waitFor();}
      await page.waitForFunction(()=>![...document.querySelectorAll('.scheduled-task-card button')].some(button=>button.textContent==='Сохраняю…'));
      const warning=(await page.locator('.scheduled-tasks-warning').allTextContents()).join(' ');
      assert.doesNotMatch(warning,/schedule_changed|wait-rule:/);
      scheduled.push({mode,state:await card.locator('.state').textContent(),cancel:await card.getByRole('button',{name:'Отменить',exact:true}).count(),receiptError:(await page.locator('.scheduled-tasks-error').allTextContents()).join(''),unknown:warning.includes('Не удалось подтвердить остановку'),refused:warning.includes('Задача уже изменилась'),reads,posts,otherWrites});
    }finally{await page.close();}
  }
  console.log('scheduled cancellation receipt fixture',JSON.stringify(scheduled));
  const expectedScheduled=[
    {mode:'receipt-read-failed',state:'отменено',cancel:0,receiptError:'Расписание сейчас недоступно. Попробуйте обновить список.',unknown:false,refused:false,reads:2,posts:[{action:'cancel'}],otherWrites:[]},
    {mode:'healthy',state:'отменено',cancel:0,receiptError:'',unknown:false,refused:false,reads:2,posts:[{action:'cancel'}],otherWrites:[]},
    {mode:'refused',state:'запланировано',cancel:1,receiptError:'',unknown:false,refused:true,reads:1,posts:[{action:'cancel'}],otherWrites:[]},
  ];
  const more=[];
  for(const mode of ['poll-failure','malformed','foreign','stale-read','same-tick']){
    const page=await browser.newPage({viewport:{width:1363,height:820}});
    const row=(suffix)=>({id:'wait-rule:'+suffix,kind:'resume-after',state:'scheduled',harness:'codex',sessionId:'fixture-session-'+suffix,sessionTitle:null,project:null,requestId:null,message:'Synthetic '+suffix,createdAt:'2026-01-01T00:00:00Z',dueAt:'2026-01-02T00:00:00Z',lastWakeAt:null,sequence:null,reason:null,overdue:false,actions:['cancel']});
    const a=row('a'),b=row('b'),terminal=t=>({...t,state:'cancelled',actions:[]});
    let reads=0,ended=false,releaseOld,oldStarted,releaseA,releaseB;const posts=[];
    const heldRead=new Promise(resolve=>releaseOld=resolve),started=new Promise(resolve=>oldStarted=resolve),heldA=new Promise(resolve=>releaseA=resolve),heldB=new Promise(resolve=>releaseB=resolve);
    try {
      if(mode==='poll-failure')await page.clock.install();
      await page.route('**/*',async route=>{
        const u=new URL(route.request().url()),method=route.request().method(),p=decodeURIComponent(u.pathname);
        if(u.origin!==origin)return route.abort();
        if(p==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
        if(p.startsWith('/assets/'))return route.fulfill({path:path.join(root,p)});
        if(method==='POST'&&p.startsWith('/api/scheduled-tasks/resume-after/')){
          const id=p.split('/').at(-1);posts.push(id);
          if(mode==='poll-failure')return route.fulfill({status:503,json:{error:'Synthetic cancellation unknown'}});
          if(mode==='malformed')return route.fulfill({json:{}});
          if(mode==='foreign')return route.fulfill({json:{task:terminal(b)}});
          if(mode==='same-tick'){await(id===a.id?heldA:heldB);if(id===a.id)ended=true;return route.fulfill({json:{task:terminal(id===a.id?a:b)}});}
          ended=true;return route.fulfill({json:{task:terminal(a)}});
        }
        if(method!=='GET')return route.abort();
        if(p==='/api/scheduled-tasks'){
          reads++;if(mode==='stale-read'&&reads===2){oldStarted();await heldRead;return route.fulfill({json:{tasks:[a],errors:[]}});}
          return route.fulfill({json:{tasks:mode==='same-tick'?[ended?terminal(a):a,b]:[ended?terminal(a):a],errors:[]}});
        }
        if(p==='/api/jobs')return route.fulfill({json:{jobs:[]}});
        return route.fulfill({json:{sessions:[],total:0,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
      });
      await page.goto(origin+'/?page=jobs');const card=page.locator('.scheduled-task-card').filter({hasText:a.id}),button=card.getByRole('button',{name:'Отменить',exact:true});await button.waitFor();
      const warning=()=>page.locator('.scheduled-tasks-warning').allTextContents().then(rows=>rows.join(' '));
      const settle=()=>page.waitForFunction(()=>![...document.querySelectorAll('.scheduled-task-card button')].some(button=>button.textContent==='Сохраняю…'));
      if(mode==='stale-read'){
        await page.getByRole('button',{name:'Обновить расписание'}).click();await started;await button.click();await page.locator('.scheduled-history > summary').click();await card.getByText('отменено',{exact:true}).waitFor();
        const late=page.waitForResponse(res=>new URL(res.url()).pathname==='/api/scheduled-tasks');releaseOld();await late;await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
        more.push({mode,state:await card.locator('.state').textContent(),cancel:await button.count(),posts,reads});
      }else if(mode==='same-tick'){
        await page.locator('.scheduled-tasks-list').evaluate(list=>{const buttons=list.querySelectorAll('button.danger-button');buttons[0].click();buttons[0].click();buttons[1].click();});
        await page.waitForTimeout(100);const admitted=posts.slice();releaseB();await page.waitForTimeout(150);
        more.push({mode,admitted,aEnabled:await card.locator('.scheduled-task-actions button').isEnabled().catch(()=>false),posts:posts.slice()});releaseA();await settle();
      }else{
        await button.click();await settle();
        if(mode==='poll-failure'){
          const polled=page.waitForResponse(res=>new URL(res.url()).pathname==='/api/scheduled-tasks');await page.clock.fastForward(15000);await polled;await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
          const afterPoll=(await warning()).includes(a.message)&&(await warning()).includes('Не удалось подтвердить остановку');ended=true;await page.getByRole('button',{name:'Обновить расписание'}).click();await page.locator('.scheduled-history > summary').click();await card.getByText('отменено',{exact:true}).waitFor();
          more.push({mode,afterPoll,terminalWarning:Boolean(await warning()),posts,reads});
        }else more.push({mode,state:await card.locator('.state').textContent(),unknown:(await warning()).includes(a.message)&&(await warning()).includes('Не удалось подтвердить остановку'),posts,reads});
      }
    }finally{releaseOld();releaseA();releaseB();await page.close();}
  }
  console.log('scheduled cancellation race/unknown fixtures',JSON.stringify(more));
  assert.deepEqual(scheduled,expectedScheduled);
  assert.deepEqual(more,[
    {mode:'poll-failure',afterPoll:true,terminalWarning:false,posts:['wait-rule:a'],reads:3},
    {mode:'malformed',state:'запланировано',unknown:true,posts:['wait-rule:a'],reads:2},
    {mode:'foreign',state:'запланировано',unknown:true,posts:['wait-rule:a'],reads:2},
    {mode:'stale-read',state:'отменено',cancel:0,posts:['wait-rule:a'],reads:3},
    {mode:'same-tick',admitted:['wait-rule:a'],aEnabled:false,posts:['wait-rule:a']},
  ]);
  // Read coverage must not turn an unavailable or malformed schedule snapshot into a verified empty list.
  const coverage=[];
  for(const mode of ['initial-failed','healthy-empty','partial-empty','malformed-after-row']){
    const page=await browser.newPage({viewport:{width:1363,height:820}});
    const task={id:'wait-rule:retained',kind:'resume-after',state:'scheduled',harness:'codex',sessionId:'fixture-session',sessionTitle:null,project:null,requestId:null,message:'Retained schedule',createdAt:'2026-01-01T00:00:00Z',dueAt:'2026-01-02T00:00:00Z',lastWakeAt:null,sequence:null,reason:null,overdue:false,actions:['cancel']};
    let reads=0;const writes=[];
    try {
      await page.route('**/*',async route=>{
        const u=new URL(route.request().url()),m=route.request().method(),p=u.pathname;
        if(u.origin!==origin)return route.abort();
        if(p==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
        if(p.startsWith('/assets/'))return route.fulfill({path:path.join(root,p)});
        if(m!=='GET'){writes.push([m,p]);return route.abort();}
        if(p==='/api/scheduled-tasks'){
          reads++;
          if(mode==='initial-failed')return route.fulfill({status:503,json:{error:'Synthetic schedule unavailable'}});
          if(mode==='partial-empty')return route.fulfill({json:{tasks:[],errors:[{source:'fixture',error:'Unread source'}]}});
          if(mode==='malformed-after-row')return route.fulfill({json:reads===1?{tasks:[task],errors:[]}:reads===2?{errors:[]}:{tasks:'invalid',errors:[]}});
          return route.fulfill({json:{tasks:[],errors:[]}});
        }
        if(p==='/api/jobs')return route.fulfill({json:{jobs:[]}});
        return route.fulfill({json:{sessions:[],total:0,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
      });
      await page.goto(origin+'/?page=jobs');const refresh=page.getByRole('button',{name:'Обновить расписание'});await refresh.waitFor();
      const settled=()=>page.waitForFunction(()=>{const button=document.querySelector('button[aria-label="Обновить расписание"]');return button&&!button.disabled;});
      const snapshot=async()=>({empty:await page.getByText('Нет задач, которые запустятся сами.',{exact:true}).count(),row:await page.locator('.scheduled-task-card').filter({hasText:task.id}).count(),error:(await page.locator('.scheduled-tasks-error').allTextContents()).join(''),partial:await page.getByText(/Не удалось получить часть расписания/).count()});
      await settled();const snapshots=[await snapshot()];
      if(mode==='malformed-after-row')for(let n=0;n<2;n++){const response=page.waitForResponse(res=>new URL(res.url()).pathname==='/api/scheduled-tasks');await refresh.click();await response;await settled();snapshots.push(await snapshot());}
      coverage.push({mode,snapshots,reads,writes});
    }finally{await page.close();}
  }
  console.log('scheduled list coverage fixture',JSON.stringify(coverage));
  assert.deepEqual(coverage,[
    {mode:'initial-failed',snapshots:[{empty:0,row:0,error:'Расписание сейчас недоступно. Попробуйте обновить список.',partial:0}],reads:1,writes:[]},
    {mode:'healthy-empty',snapshots:[{empty:1,row:0,error:'',partial:0}],reads:1,writes:[]},
    {mode:'partial-empty',snapshots:[{empty:0,row:0,error:'',partial:1}],reads:1,writes:[]},
    {mode:'malformed-after-row',snapshots:[{empty:0,row:1,error:'',partial:0},...Array(2).fill({empty:0,row:1,error:'Расписание сейчас недоступно. Попробуйте обновить список.',partial:0})],reads:3,writes:[]},
  ]);
} finally { await browser.close(); }
