import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';
const {chromium}=await import(process.env.PLAYWRIGHT_MODULE || 'playwright-core');
const root=path.resolve(process.env.BUILD_DIR || 'dist/web-static');
const origin='https://quota-wait-fixture.test';
const hostId='fixture-host',harness='opencode',id='ses_quota_fixture';
const session={id,harness,hostId,title:'Quota fixture',cwd:'/workspace/fixture',status:'idle',messageCount:2,meta:{humanStopHeld:false}};
const timestamp='2026-12-26T00:00:00Z';
const messages=[{id:'u',role:'user',text:'Fixture question',timestamp,parts:[]},{id:'a',role:'assistant',text:'Fixture failed answer',timestamp,parts:[]}];
const event=m=>({eventId:m.id,kind:'message',author:{kind:m.role==='user'?'human':'assistant',sourceRole:m.role},text:m.text,displayMessage:m});
const label='Лимит исчерпан. Автопродолжение ждёт обновления лимита.';
const browser=await chromium.launch({executablePath:process.env.HERDER_FIXTURE_CHROMIUM});
try{
  for(const mode of ['codex-error','codex-running','long-newer','long-held','confirmed','absent','stale','newer','held-refresh','held-busy','hold-unknown','codex-confirmed','codex-newer']){
    const page=await browser.newPage({viewport:{width:1363,height:820}});
    try{
      const long=mode.startsWith('long-'), codex=long||mode.startsWith('codex-'), fixtureHarness=codex?'codex':harness, fixtureId=codex?'thr_quota_fixture':id;
      const fixtureSession={...session,id:fixtureId,harness:fixtureHarness,messageCount:long?300:codex?1:2,status:mode==='codex-error'?'error':mode==='codex-running'?'running':'idle'};
      const observedAtMs=Date.now()-(mode==='stale'?120_001:0);
      const proof=mode==='absent'?undefined:{state:'waiting_for_quota',...(long?{}:{messageId:codex?'u':'a'}),observedAtMs};
      const allRows=long?Array.from({length:300},(_,i)=>({id:'m'+i,role:i%2?'assistant':'user',text:'Fixture item '+i,timestamp:new Date(observedAtMs-60000+(i*100)).toISOString(),parts:[]})):undefined;
      const nativeRows=long?allRows.slice(-12):codex?[{...messages[0],turn_id:'failed-turn'}]:messages;
      const newer={id:'n',role:'user',text:'Fixture newer',timestamp:new Date(observedAtMs+1).toISOString(),parts:[],...(codex?{turn_id:'new-turn'}:{})};
      let rows=!long&&mode.endsWith('newer')?[...nativeRows,newer]:nativeRows;
      const writes=[], oldWaitReads=[], settingReads=[];
      let held=mode==='hold-unknown'?undefined:false, detailReads=0, transcriptReads=0, pinnedRead=false;
      let releaseBusy, busyStarted;const busyRelease=new Promise(resolve=>{releaseBusy=resolve;}), busyRead=new Promise(resolve=>{busyStarted=resolve;});
      await page.addInitScript(()=>{
        window.EventSource=class {
          constructor(url){if(String(url).includes('/api/events/stream'))window.fixtureEvents=this;}
          close(){}
        };
      });
      await page.route('**/*',async route=>{
        const url=new URL(route.request().url());
        if(url.origin!==origin)return route.abort();
        if(route.request().method()!=='GET'){writes.push(url.pathname);return route.abort();}
        if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
        if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
        if(url.pathname==='/api/fleet/hosts')return route.fulfill({json:{hosts:[],complete:true,defaultHostId:hostId,scopeKey:'fixture'}});
        if(url.pathname==='/api/fleet/inventory')return route.fulfill({json:{hosts:[],pages:[],scopeKey:'fixture'}});
        if(url.pathname==='/api/adapters')return route.fulfill({json:{adapters:[{id:fixtureHarness,active:true,capabilities:{}}]}});
        if(url.pathname==='/api/quota-recovery/waits'){oldWaitReads.push(url.pathname);return route.fulfill({json:{available:false,reason:'not_ported',wait:null,waits:[]}});}
        if(url.pathname.startsWith('/api/session-autostart/sessions/')){settingReads.push(url.pathname);return route.fulfill({json:{enabled:true,source:'session',waitForQuota:true,waitForQuotaSource:'session',fallbackForQuota:false}});}
        if(url.pathname.endsWith('/inspect'))return route.fulfill({status:503,json:{available:false}});
        if(url.pathname.endsWith('/details')){
          const json={session:{...fixtureSession,meta:{humanStopHeld:held}},messages:rows};
          // The page opens the session once more when the machine list arrives; only that read names
          // the machine in its first request, and it cancels the one before. Hold the read that counts.
          if(url.searchParams.get('limit')==='12'&&url.searchParams.has('runtimeHostId'))pinnedRead=true;
          // held-busy: this read already took the old state, the event comes before its answer.
          detailReads++;
          if(mode==='held-busy'&&pinnedRead&&url.searchParams.get('limit')==='50'){busyStarted();await busyRelease;}
          return route.fulfill({json});
        }
        if(url.pathname.endsWith('/transcript')){transcriptReads++;return route.fulfill({json:{session:fixtureSession,transcript:{scope:{hostId,harness:fixtureHarness,nativeSessionId:fixtureId},events:(long?allRows.slice(0,100):rows).map(event),order:'latest',complete:!long,nativeComplete:!codex,nextCursor:long?'tail:100':null,totalEvents:long?300:rows.length,source:codex?'codex-rollout':'native-complete-export',quotaStop:proof},steerEndpoint:''}});}
        return route.fulfill({json:{sessions:[fixtureSession],total:1,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
      });
      await page.goto(origin+'/#/session/'+encodeURIComponent(fixtureHarness+':'+fixtureId));
      await page.getByText(long?'Fixture item 99':codex?'Fixture question':'Fixture failed answer',{exact:true}).first().waitFor({timeout:12000});
      if(long||mode==='confirmed'||mode==='held-refresh'||mode==='codex-confirmed'||mode==='codex-error')await page.getByText(label,{exact:true}).waitFor({timeout:10000});
      if(long||mode==='held-refresh'||mode==='held-busy'){
        if(mode==='held-busy')await busyRead;
        const previousDetails=detailReads, previousTranscripts=transcriptReads;
        if(mode==='long-newer')rows=[...rows,newer];else held=true;
        // The page starts its jobs read later (120 ms) than its details read (90 ms) after an event,
        // so this request shows that the event reached the read gate while the answer was still held.
        const eventHandled=mode==='held-busy'&&page.waitForRequest(r=>new URL(r.url()).pathname==='/api/jobs',{timeout:10000});
        await page.evaluate(()=>window.fixtureEvents.onmessage({data:JSON.stringify({sequence:1,uri:'herder://sessions/fixture',action:'updated'})}));
        if(mode==='held-busy'){await page.evaluate(()=>window.fixtureEvents.onmessage({data:JSON.stringify({sequence:2,uri:'herder://jobs/fixture',action:'updated'})}));await eventHandled;releaseBusy();}
        // Count reads that began after the event: an answer seen now may belong to an earlier read.
        for(const deadline=Date.now()+10000;detailReads<=previousDetails&&Date.now()<deadline;)await page.waitForTimeout(25);
        assert.ok(detailReads>previousDetails,mode+': the event must cause a new details read');
        await page.getByText(label,{exact:true}).waitFor({state:'hidden',timeout:3000});
        if(mode!=='long-newer')assert.equal(transcriptReads,previousTranscripts,'hold-only details refresh must suppress old identical transcript');
      }
      else if(mode!=='confirmed'&&mode!=='codex-confirmed'&&mode!=='codex-error') {await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));assert.equal(await page.getByText(label,{exact:true}).count(),0);}
      if(mode==='confirmed'){
        const inspector=page.getByRole('button',{name:'Панель сессии'});
        if(await inspector.getAttribute('aria-pressed')!=='true')await inspector.click();
        await page.locator('summary').filter({hasText:'Управление и автопилот'}).click();
        await page.getByRole('switch',{name:'Ожидание квоты для текущей сессии'}).waitFor();
        assert.equal(await page.getByRole('switch',{name:'Ожидание квоты для текущей сессии'}).isChecked(),true);
        assert.ok(settingReads.length>0,'existing wait setting endpoint is still read');
        assert.equal(await page.getByText('Состояние ожидания',{exact:true}).count(),0,'dead status subpanel is absent');
        assert.deepEqual(oldWaitReads,[],'never request the retired diagnostic');
      }
      assert.equal(await page.getByText(/Продолжу сам, когда/).count(),0);
      assert.deepEqual(writes,[]);
      console.log('quota wait '+mode+': PASS');
    }finally{await page.close();}
  }
}finally{await browser.close();}
