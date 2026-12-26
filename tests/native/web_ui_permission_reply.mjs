// Actual compiled panel component, synthetic intercepted HTTP only.
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || 'playwright-core');
const root = path.resolve(process.env.BUILD_DIR || 'dist/web-static');
const origin='https://bezharness-permission-fixture.test';
const browser=await chromium.launch({executablePath:process.env.HERDER_FIXTURE_CHROMIUM,args:['--no-sandbox']});
try {
  for (const outcomeA of ['mode_readonly','request_gone','unknown','detail_changed','missing_detail','long_detail','resource_detail','long_resources','ordered','ordered_all','stale_metadata']) {
    const hostId='fixture-host',harness='opencode',id='ses_fixture';
    const target={hostId,harness,sessionId:id};
    const session={id,harness,hostId,title:'Synthetic permission',cwd:'/workspace/fixture',status:'needs_input',needsPermission:true,meta:{}};
    let pending='permission_A',finishA,changed=false,blocked=true;
    if(outcomeA==='stale_metadata')session.permissionDetails={id:'permission_B',toolName:'Stale metadata'};
    const holdA=new Promise(resolve=>{finishA=resolve});
    const posts=[],modeRequests=[];
    let modeReads=0;
    const page=await browser.newPage({viewport:{width:1280,height:850}});
    page.setDefaultTimeout(5000);
    try {
      if(outcomeA==='mode_readonly')await page.addInitScript(()=>{
        localStorage.setItem('agent-herder.layout',JSON.stringify({chatListOpen:true,inspectorOpen:true,headerOpen:true,listFilter:'all'}));
        const key='agent-herder.permission-mode-attempts:'+JSON.stringify(['fixture-host','opencode','ses_fixture']);
        localStorage.setItem(key,'[]');
        window.fixtureModeStorageCalls=[];
        for(const method of ['getItem','setItem','removeItem']){
          const original=Storage.prototype[method];
          Storage.prototype[method]=function(k,...args){
            if(k===key)window.fixtureModeStorageCalls.push(method);
            return original.call(this,k,...args);
          };
        }
      });
      await page.route('**/*',async route=>{
        const req=route.request(),url=new URL(req.url()),method=req.method(),p=url.pathname;
        if(url.origin!==origin)return route.abort();
        if(p==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
        if(p.startsWith('/assets/'))return route.fulfill({path:path.join(root,p)});
        if(p.endsWith('/permissions')){
          modeRequests.push(method);
          if(method!=='GET')return route.fulfill({status:405,json:{ok:false}});
          return route.fulfill({json:{available:true,permissionState:{target,scope:'session',currentMode:++modeReads===1?'default':'plan',canSetMode:false,pendingCount:2,observedAt:'2026-12-25T00:00:00Z'}}});
        }
        if(method==='POST'&&p.includes('/permissions/')){
          const permissionId=p.split('/').at(-1),body=req.postDataJSON();
          posts.push([permissionId,body]);
          if(permissionId==='permission_A')await holdA;
          const state=permissionId==='permission_A'?(['long_detail','long_resources','ordered','ordered_all'].includes(outcomeA)||outcomeA==='detail_changed'&&changed?'request_gone':outcomeA):'request_gone';
          if(state==='detail_changed'){
            changed=true;
            return route.fulfill({json:{target,permissionId,state,response:body.response,detailHash:body.detailHash,nonRetryable:false,ok:false}});
          }
          // A finishes while the next exact request is pending; a stale A read
          // after B must not reactivate A's local or durable single-admission fence.
          pending=permissionId==='permission_A'?'permission_B':outcomeA==='ordered'?'native_only':outcomeA==='ordered_all'?'none':'permission_A';
          return route.fulfill({json:{target,permissionId,state,response:body.response,detailHash:body.detailHash,ok:state==='request_gone'}});
        }
        if(method!=='GET')throw Error('unexpected mutation '+method+' '+p);
        if(outcomeA==='stale_metadata'&&p.endsWith('/permissions/permission_B')){
          return route.fulfill({json:blocked?{target,permissionId:'permission_B',state:'unsupported',pendingCount:3}:{target,permissionId:'permission_B',state:'actionable',pendingCount:2,position:2,detail:{toolName:'Fixture tool',command:'printf permission_B'},detailHash:'b'.repeat(64)}});
        }
        if(p.endsWith('/permissions-actionable')){
          if(pending==='native_only'||pending==='none')return route.fulfill({json:{target,permissionId:'',state:pending==='native_only'?'unsupported':'stale',pendingCount:pending==='native_only'?1:0}});
          const detail=outcomeA==='long_resources'?{toolName:'Fixture tool',command:'resource list',resources:['x'.repeat(150)+pending,'suffix-resource']}:outcomeA==='resource_detail'?{toolName:'Fixture tool',command:'a, b',resources:['a','b']}:outcomeA==='missing_detail'?{}:{toolName:'Fixture tool',reason:'Fixture reason',command:outcomeA==='long_detail'?'printf '+'x'.repeat(150)+pending:'printf '+pending+(changed&&pending==='permission_A'?' changed':'')};
          return route.fulfill({json:{target,permissionId:pending,state:'actionable',detail,detailHash:pending==='permission_A'?(changed?'c':'a').repeat(64):'b'.repeat(64),...(['ordered','ordered_all'].includes(outcomeA)?{pendingCount:outcomeA==='ordered'?(pending==='permission_A'?3:2):(pending==='permission_A'?2:1),position:outcomeA==='ordered'?2:1}:{})}});
        }
        if(p.endsWith('/inspect'))return route.fulfill({status:503,json:{error:'fixture unavailable'}});
        if(p==='/api/fleet/hosts')return route.fulfill({json:{hosts:[],complete:true,defaultHostId:hostId,scopeKey:'fixture'}});
        if(p==='/api/fleet/inventory')return route.fulfill({json:{hosts:[],pages:[],scopeKey:'fixture'}});
        if(p.startsWith('/api/sessions/')&&p.endsWith('/details'))return route.fulfill({json:{session,messages:[]}});
        return route.fulfill({json:{sessions:[session],total:1,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
      });
      await page.goto(origin+'/#/session/'+encodeURIComponent(harness+':'+id));
      if(outcomeA==='mode_readonly'){
        await page.getByRole('region',{name:'Запрос разрешения'}).waitFor();
        const inspector=page.getByRole('complementary',{name:'Сводка сессии'});
        const toggle=page.getByRole('button',{name:'Панель сессии',exact:true});
        await toggle.waitFor();
        if(await toggle.getAttribute('aria-pressed')!=='true')await toggle.click();
        await inspector.waitFor();
        await inspector.getByText('Разрешения и диагностика',{exact:true}).click();
        const mode=inspector.getByRole('region',{name:'Режим разрешений сессии'});
        await mode.getByText('default',{exact:true}).waitFor();
        await mode.getByText('2',{exact:true}).waitFor();
        await mode.getByRole('button',{name:'Обновить',exact:true}).click();
        await mode.getByText('plan',{exact:true}).waitFor();
        assert.equal(await mode.locator('select').count(),0);
        assert.equal(await mode.getByText('Применить к этой сессии',{exact:true}).count(),0);
        assert.deepEqual(modeRequests,['GET','GET']);
        assert.deepEqual(await page.evaluate(()=>window.fixtureModeStorageCalls),[],'retired mode attempt storage is untouched');
        assert.equal(posts.length,0);
        console.log('PASS read-only permission mode and refresh, no mode mutation or retired storage access');continue;
      }
      const strip=page.getByRole('region',{name:'Запрос разрешения'});
      const allow=strip.getByRole('button',{name:'Разрешить',exact:true});
      if(outcomeA==='stale_metadata'){
        await strip.getByText('Ответьте в нативном окне',{exact:true}).waitFor();
        assert.equal(await allow.count(),0);assert.equal(posts.length,0);
        blocked=false;
        await strip.getByRole('button',{name:'Обновить'}).click();
        await strip.getByText('Запрос 2 из 2',{exact:true}).waitFor();
        await allow.waitFor();
        const sent=page.waitForRequest(r=>r.method()==='POST'&&r.url().endsWith('/permission_B'));
        await allow.click();await sent;
        assert.equal(posts.length,1);
        console.log('PASS stale targeted metadata cannot skip pending earlier request');continue;
      }
      if(outcomeA==='missing_detail'){
        await strip.getByText('Ответьте в нативном окне',{exact:true}).waitFor();
        assert.equal(await allow.count(),0);assert.equal(posts.length,0);
        console.log('PASS missing meaningful detail native window');continue;
      }
      if(outcomeA==='long_detail'||outcomeA==='long_resources'){
        const longText=outcomeA==='long_detail'?'printf '+'x'.repeat(150)+'permission_A':JSON.stringify(['x'.repeat(150)+'permission_A','suffix-resource']);
        await strip.getByText(Array.from(longText).slice(0,120).join('')+'…',{exact:true}).waitFor();
        assert.equal(await allow.count(),0,'truncated native facts cannot expose Allow until full exact detail is inspected');
        assert.equal(posts.length,0);
        await strip.getByRole('button',{name:/Нужно разрешение/}).click();
        if(outcomeA==='long_detail')await strip.getByText(longText,{exact:true}).waitFor();
        else assert.deepEqual(JSON.parse(await strip.locator('[aria-label="Точные ресурсы полностью"]').innerText()),['x'.repeat(150)+'permission_A','suffix-resource']);
        await allow.waitFor();
        const sent=page.waitForRequest(r=>r.method()==='POST'&&r.url().endsWith('/permission_A'));
        await allow.click();await sent;finishA();
        await strip.getByText(/Запрос: permission_B/).waitFor();
        assert.equal(await allow.count(),0,'new exact hash with same truncated prefix requires fresh full inspection');
        assert.equal(posts.length,1);
        console.log('PASS full bound inspection before Allow and reset for new hash '+outcomeA);continue;
      }
      if(!['ordered','ordered_all'].includes(outcomeA))await allow.waitFor();
      if(outcomeA==='resource_detail'){
        const shown=strip.locator('[aria-label="Точные ресурсы"]');await shown.waitFor();assert.equal(await shown.innerText(),'["a","b"]');
        await strip.getByRole('button',{name:/Нужно разрешение/}).click();
        assert.deepEqual(JSON.parse(await strip.locator('[aria-label="Точные ресурсы полностью"]').innerText()),['a','b']);
        assert.equal(posts.length,0);console.log('PASS exact unjoined resource list visible');continue;
      }
      if(outcomeA==='ordered'||outcomeA==='ordered_all'){
        const firstLabel=outcomeA==='ordered'?'Запрос 2 из 3':'Запрос 1 из 2';
        await strip.getByText(firstLabel,{exact:true}).waitFor();
        await allow.waitFor();
        await strip.getByText('printf permission_A',{exact:true}).waitFor();
        assert.equal(posts.length,0);
        const first=page.waitForRequest(r=>r.method()==='POST'&&r.url().endsWith('/permission_A'));
        await allow.click();await first;finishA();
        await strip.getByText(outcomeA==='ordered'?'Запрос 2 из 2':'Запрос 1 из 1',{exact:true}).waitFor();
        await strip.getByText('printf permission_B',{exact:true}).waitFor();
        assert.equal(posts.length,1,'no automatic next answer');
        const second=page.waitForRequest(r=>r.method()==='POST'&&r.url().endsWith('/permission_B'));
        await strip.getByRole('button',{name:'Запретить',exact:true}).click();await second;
        await strip.getByText(outcomeA==='ordered'?'Всего ожидают: 1':'Всего ожидают: 0',{exact:true}).waitFor();
        if(outcomeA==='ordered')await strip.getByText('Ответьте в нативном окне',{exact:true}).waitFor();
        assert.equal(await allow.count(),0);assert.equal(posts.length,2);
        assert.deepEqual(posts.map(p=>p[0]),['permission_A','permission_B']);
        console.log('PASS native-order sequence with honest pending total '+outcomeA);continue;
      }
      // Informed approval must show native details in the collapsed controls.
      await strip.getByText('Fixture tool',{exact:true}).waitFor();
      await strip.getByText('printf permission_A',{exact:true}).waitFor();
      await strip.getByRole('button',{name:/Нужно разрешение/}).click();
      await strip.getByText(/Запрос: permission_A/).waitFor();
      const sentA=page.waitForRequest(r=>r.method()==='POST'&&r.url().endsWith('/permission_A'));
      await allow.click();
      await sentA;
      assert.equal(posts.length,1);
      finishA();
      if(outcomeA==='detail_changed'){
        await strip.getByText('printf permission_A changed',{exact:true}).first().waitFor();
        await allow.waitFor();
        assert.equal(posts.length,1,'detail_changed must never auto retry');
        const changedSend=page.waitForResponse(r=>r.request().method()==='POST'&&r.url().endsWith('/permission_A'));
        await allow.click();await changedSend;
        await strip.getByText(/Запрос: permission_B/).waitFor();
        assert.deepEqual(posts,[['permission_A',{hostId,response:'allow',remember:false,detailHash:'a'.repeat(64)}],['permission_A',{hostId,response:'allow',remember:false,detailHash:'c'.repeat(64)}]]);
        console.log('PASS preclaim detail change needs fresh explicit click');continue;
      }
      await strip.getByText(/Запрос: permission_B/).waitFor();
      // This is the P2 RED: an unkeyed result from A used to hide B forever.
      await allow.waitFor();
      assert.equal(await allow.isEnabled(),true);
      const sentB=page.waitForResponse(r=>r.request().method()==='POST'&&r.url().endsWith('/permission_B'));
      await strip.getByRole('button',{name:'Запретить',exact:true}).click();
      await sentB;
      await strip.getByText(/Запрос: permission_A/).waitFor();
      assert.equal(await allow.count(),0,'old A must remain fenced even if a stale actionability read repeats A');
      assert.deepEqual(posts,[['permission_A',{hostId,response:'allow',remember:false,detailHash:'a'.repeat(64)}],['permission_B',{hostId,response:'deny',remember:false,detailHash:'b'.repeat(64)}]]);
      console.log('PASS exact A→B→stale A '+outcomeA);
    } catch(error){if(outcomeA==='mode_readonly')console.error((await page.locator('body').innerText()).slice(-4000));throw error;} finally {finishA();await page.close();}
  }
} finally {await browser.close();}
