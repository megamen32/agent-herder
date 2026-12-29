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
      let held=mode==='hold-unknown'?undefined:false, detailReads=0, transcriptReads=0;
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
          // Hold the exact machine-named full read; the event arrives after it took the old state.
          detailReads++;
          if(mode==='held-busy'&&url.searchParams.get('runtimeHostId')===hostId&&url.searchParams.get('limit')==='50'){busyStarted();await busyRelease;}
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

  // Host-directory hydration is not a new visit when the exact current local response is verified.
  const cold=[];
  for(const mode of ['same-local','known-scope-change','unknown-first','different-local-host']){
    const page=await browser.newPage({viewport:{width:1363,height:820}});
    const coldId='ses_cold_scope',coldSession={...session,id:coldId,title:'Cold exact fixture'},key=harness+':'+coldId;
    let scope='scope-fixture-1',quick=[],full=[],transcripts=[],targets=[],autostarts=[],writes=[],hostReads=0,holdFirstFull=mode==='known-scope-change',holdQuick=mode==='unknown-first';
    let releaseHosts,releaseOldFull,releaseFirstQuick,oldFullStarted,firstQuickStarted;
    const hostsGate=new Promise(resolve=>releaseHosts=resolve),fullGate=new Promise(resolve=>releaseOldFull=resolve),quickGate=new Promise(resolve=>releaseFirstQuick=resolve);
    const fullStarted=new Promise(resolve=>oldFullStarted=resolve),quickStarted=new Promise(resolve=>firstQuickStarted=resolve);
    await page.addInitScript(()=>{
      const timeout=window.setTimeout.bind(window),interval=window.setInterval.bind(window);
      window.fixtureHydrates=[];window.fixtureDelayHydration=true;
      window.setTimeout=(fn,delay,...args)=>delay===40&&window.fixtureDelayHydration?(window.fixtureHydrates.push(()=>timeout(fn,0,...args)),1):timeout(fn,delay,...args);
      window.fixtureReleaseHydration=()=>{window.fixtureDelayHydration=false;for(const fn of window.fixtureHydrates.splice(0))fn();};
      window.setInterval=(fn,delay,...args)=>{if(delay===60000)window.fixtureRefreshDirectory=()=>fn(...args);return interval(fn,delay,...args);};
      window.EventSource=class{close(){}};
    });
    try{
      await page.route('**/*',async route=>{
        const u=new URL(route.request().url()),m=route.request().method(),p=u.pathname;
        if(u.origin!==origin)return route.abort();
        if(m!=='GET'){writes.push(m+':'+p);return route.abort();}
        if(p==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
        if(p.startsWith('/assets/'))return route.fulfill({path:path.join(root,p)});
        if(p==='/api/fleet/hosts'){hostReads++;if(hostReads===1)await hostsGate;return route.fulfill({json:{hosts:[],complete:true,defaultHostId:mode==='different-local-host'?'other-local-host':hostId,scopeKey:scope}});}
        if(p==='/api/fleet/inventory')return route.fulfill({json:{hosts:[],pages:[],scopeKey:scope}});
        if(p.endsWith('/details')){
          const target=u.searchParams.get('runtimeHostId'),capturedScope=scope,body={session:coldSession,messages:[{id:capturedScope,role:'user',text:'Cold '+capturedScope,timestamp,parts:[]}],history:{complete:u.searchParams.get('limit')==='50'}};
          if(u.searchParams.get('limit')==='12'){quick.push({target,scope:capturedScope});if(holdQuick){holdQuick=false;firstQuickStarted();await quickGate;}}
          else {full.push({target,scope:capturedScope});if(holdFirstFull){holdFirstFull=false;oldFullStarted();await fullGate;}}
          return route.fulfill({json:body}).catch(()=>{});
        }
        if(p.endsWith('/transcript')){
          transcripts.push(p);
          const rows=[{id:scope,role:'user',text:'Cold '+scope,timestamp,parts:[]}];
          return route.fulfill({json:{session:coldSession,transcript:{scope:{hostId,harness,nativeSessionId:coldId},events:rows.map(event),order:'latest',complete:true,nativeComplete:true,totalEvents:1,source:'native-complete-export'},steerEndpoint:''}});
        }
        if(p==='/api/session-target'){targets.push([u.searchParams.get('harness'),u.searchParams.get('sessionId')]);return route.fulfill({json:{sessionId:coldId,harness,hostId,cwd:'/workspace/cold-target',previous:{hostId,cwd:coldSession.cwd},state:'unchanged'}});}
        if(p.startsWith('/api/session-autostart/sessions/')){autostarts.push(p);return route.fulfill({json:{enabled:true,source:'session',waitForQuota:true,waitForQuotaSource:'session',fallbackForQuota:false}});}
        return route.fulfill({json:{sessions:[coldSession],total:1,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],requests:[],overview:[],adapters:[]}});
      });
      await page.goto(origin+'/#/session/'+encodeURIComponent(key)+'?hostId='+encodeURIComponent(hostId));
      const verified=()=>page.waitForFunction(({hostId,coldId})=>{const pane=document.querySelector('.chat-pane');return pane?.dataset.detailsVerified==='true'&&pane.dataset.hostId===hostId&&pane.dataset.nativeSessionId===coldId;},{hostId,coldId});
      if(mode==='unknown-first')await quickStarted;else{await page.getByText('Cold scope-fixture-1',{exact:true}).first().waitFor();await page.waitForFunction(()=>window.fixtureHydrates.length>0);}
      const inventory=page.waitForResponse(res=>new URL(res.url()).pathname==='/api/fleet/inventory');
      if(mode==='different-local-host')scope='scope-fixture-2';
      releaseHosts();await inventory;
      if(mode==='unknown-first')releaseFirstQuick();
      await page.evaluate(()=>window.fixtureReleaseHydration());
      if(mode==='known-scope-change'){
        await fullStarted;scope='scope-fixture-2';
        const refreshed=page.waitForResponse(res=>new URL(res.url()).pathname==='/api/fleet/inventory');
        await page.evaluate(()=>window.fixtureRefreshDirectory());await refreshed;
        await page.getByText('Cold scope-fixture-2',{exact:true}).first().waitFor();releaseOldFull();
      }
      await verified();
      const expectedScope=['known-scope-change','different-local-host'].includes(mode)?'scope-fixture-2':'scope-fixture-1';
      await page.getByText('Cold '+expectedScope,{exact:true}).first().waitFor();
      await page.locator('.message-column[aria-busy="true"]').waitFor({state:'hidden'});
      if(mode==='same-local')for(const deadline=Date.now()+10000;(!transcripts.length||!targets.length||!autostarts.length)&&Date.now()<deadline;)await page.waitForTimeout(25);
      const cached=async scopeKey=>page.evaluate(async key=>{
        const db=await new Promise((resolve,reject)=>{const request=indexedDB.open('agent-herder-session-views',1);request.onsuccess=()=>resolve(request.result);request.onerror=()=>reject(request.error);});
        try{if(!db.objectStoreNames.contains('views'))return null;const row=await new Promise((resolve,reject)=>{const req=db.transaction('views','readonly').objectStore('views').get(key);req.onsuccess=()=>resolve(req.result);req.onerror=()=>reject(req.error);});return row?JSON.parse(row.json).messages.at(-1)?.id:null;}finally{db.close();}
      },JSON.stringify([scopeKey,hostId,harness,coldId]));
      let oldCache=await cached('scope-fixture-1'),freshCache=await cached('scope-fixture-2');
      for(let i=0;i<30&&mode!=='different-local-host'&&!(mode==='known-scope-change'?freshCache:oldCache);i++){await page.waitForTimeout(20);oldCache=await cached('scope-fixture-1');freshCache=await cached('scope-fixture-2');}
      cold.push({mode,quick:quick.length,full:full.length,transcripts:transcripts.length,targets:targets.length,autostarts:autostarts.length,allPinned:[...quick,...full].every(row=>row.target===hostId),targetExact:targets.every(row=>row[0]===harness&&row[1]===coldId),old:await page.getByText('Cold scope-fixture-1',{exact:true}).first().count(),fresh:await page.getByText('Cold scope-fixture-2',{exact:true}).first().count(),oldCache,freshCache,writes});
    }finally{releaseHosts();releaseOldFull();releaseFirstQuick();await page.close();}
  }
  console.log('cold local scope fixture',JSON.stringify(cold));
  const [sameLocal,knownChange,unknownFirst,differentHost]=cold;
  assert.deepEqual(sameLocal,{mode:'same-local',quick:1,full:1,transcripts:1,targets:1,autostarts:1,allPinned:true,targetExact:true,old:1,fresh:0,oldCache:'scope-fixture-1',freshCache:null,writes:[]});
  // The re-mount timing may allow an earlier ancillary read to be cancelled.
  // Only the verified scope, visible history, cache ownership and lack of writes matter.
  for(const result of [knownChange,unknownFirst,differentHost]){
    assert.ok(result.allPinned&&result.targetExact,result.mode+': every request stays pinned');
    assert.ok(result.quick>0&&result.full>0,result.mode+': history was read');
    assert.deepEqual(result.writes,[],result.mode+': no writes');
  }
  assert.deepEqual([knownChange.old,knownChange.fresh,knownChange.oldCache,knownChange.freshCache],[0,1,null,'scope-fixture-2']);
  assert.deepEqual([unknownFirst.old,unknownFirst.fresh,unknownFirst.oldCache,unknownFirst.freshCache],[1,0,'scope-fixture-1',null]);
  assert.deepEqual([differentHost.old,differentHost.fresh,differentHost.oldCache,differentHost.freshCache],[0,1,null,null]);

}finally{await browser.close();}
