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
    const failed=[];
    const warnings=()=>jobsPage.locator('.background-jobs-panel .statistics-warning').allTextContents().then(lines=>lines.join(' '));
    const settle=async()=>{
      await jobsPage.waitForFunction(()=>[...document.querySelectorAll('.jobs-list button.danger-button')].every(button=>!button.disabled));
      await jobsPage.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
    };
    for(const [mode,id] of [['http','job-a'],['network','job-b']]){
      failMode=mode;
      const beforeReads=reads,beforeCancels=cancels.length,beforeErrors=pageErrors.length;
      const requestPath='/api/jobs/'+id+'/cancel';
      const settled=mode==='http'
        ? jobsPage.waitForResponse(res=>res.request().method()==='POST'&&new URL(res.url()).pathname===requestPath,{timeout:10000})
        : jobsPage.waitForEvent('requestfailed',{predicate:req=>req.method()==='POST'&&new URL(req.url()).pathname===requestPath,timeout:10000});
      const button=jobsPage.locator('.job-card').filter({hasText:id}).getByRole('button',{name:'Отмена',exact:true});
      await Promise.all([button.click(),settled]);await settle();
      const warning=await warnings();
      failed.push({mode,reloads:reads-beforeReads,posts:cancels.length-beforeCancels,unknown:warning.includes(id)&&warning.includes('Исход неизвестен'),detail:mode==='http'?warning.includes('fixture cancel refusal'):Boolean(warning),unhandled:pageErrors.length-beforeErrors});
    }
    failMode='parallel';
    const parallelStart=cancels.length,parallelReads=reads;
    const parallelA=jobsPage.waitForRequest(req=>req.method()==='POST'&&new URL(req.url()).pathname==='/api/jobs/job-a/cancel',{timeout:10000});
    const parallelB=jobsPage.waitForRequest(req=>req.method()==='POST'&&new URL(req.url()).pathname==='/api/jobs/job-b/cancel',{timeout:10000});
    await Promise.all([jobsPage.locator('.jobs-list').evaluate(list=>{const buttons=list.querySelectorAll('button.danger-button');buttons[0].click();buttons[0].click();buttons[1].click();}),parallelA,parallelB]);
    releaseParallelFailures();await settle();
    const both=await warnings();
    const observed={a:both.includes('job-a')&&both.includes('parallel A refusal'),b:both.includes('job-b'),posts:cancels.slice(parallelStart).map(item=>item.id).sort(),reloads:reads-parallelReads};
    failMode=undefined;
    const successStart=cancels.length,successReads=reads;
    const success=jobsPage.waitForResponse(res=>res.request().method()==='POST'&&new URL(res.url()).pathname==='/api/jobs/job-a/cancel',{timeout:10000});
    await Promise.all([jobsPage.locator('.job-card').filter({hasText:'job-a'}).getByRole('button',{name:'Отмена',exact:true}).click(),success]);await settle();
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
    await Promise.all([jobsPage.locator('.jobs-list').evaluate(list=>{const buttons=list.querySelectorAll('button.danger-button');buttons[0].click();buttons[1].click();}),againA,againB]);await settle();
    const activeWarnings=await warnings();
    const pending={a:activeWarnings.includes('job-a'),b:activeWarnings.includes('job-b'),prefixed:activeWarnings.includes('Не удалось обновить задачи:'),posts:cancels.slice(repeatStart).map(item=>item.id).sort(),reloads:reads-repeatReads};
    rows[0].state='completed';
    const beforeTerminal=reads,beforeWrites=cancels.length;
    await refresh.click();
    await jobsPage.locator('.job-card').filter({hasText:'job-a'}).getByText('Завершена',{exact:true}).waitFor();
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
} finally { await browser.close(); }
