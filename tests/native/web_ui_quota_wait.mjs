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
  for(const mode of ['confirmed','absent','stale','newer','held-refresh','hold-unknown']){
    const page=await browser.newPage({viewport:{width:1363,height:820}});
    try{
      const observedAtMs=Date.now()-(mode==='stale'?120_001:0);
      const proof=mode==='absent'?undefined:{state:'waiting_for_quota',messageId:'a',observedAtMs};
      const rows=mode==='newer'?[...messages,{id:'n',role:'user',text:'Fixture newer',timestamp,parts:[]}]:messages;
      const writes=[];
      let held=mode==='hold-unknown'?undefined:false, detailReads=0, transcriptReads=0;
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
        if(url.pathname==='/api/adapters')return route.fulfill({json:{adapters:[{id:harness,active:true,capabilities:{}}]}});
        if(url.pathname.endsWith('/details')){detailReads++;return route.fulfill({json:{session:{...session,meta:{humanStopHeld:held}},messages:rows}});}
        if(url.pathname.endsWith('/transcript')){transcriptReads++;return route.fulfill({json:{session,transcript:{scope:{hostId,harness,nativeSessionId:id},events:rows.map(event),order:'latest',complete:true,nativeComplete:true,nextCursor:null,source:'native-complete-export',quotaStop:proof},steerEndpoint:''}});}
        return route.fulfill({json:{sessions:[session],total:1,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
      });
      await page.goto(origin+'/#/session/'+encodeURIComponent(harness+':'+id));
      await page.getByText('Fixture failed answer',{exact:true}).first().waitFor({timeout:12000});
      if(mode==='confirmed'||mode==='held-refresh')await page.getByText(label,{exact:true}).waitFor({timeout:10000});
      if(mode==='held-refresh'){
        const previousDetails=detailReads, previousTranscripts=transcriptReads;
        held=true;
        const detailResponse=page.waitForResponse(r=>new URL(r.url()).pathname.endsWith('/details'),{timeout:10000});
        await page.evaluate(()=>window.fixtureEvents.onmessage({data:JSON.stringify({sequence:1,uri:'herder://sessions/fixture',action:'updated'})}));
        await detailResponse;
        assert.ok(detailReads>previousDetails);
        await page.getByText(label,{exact:true}).waitFor({state:'hidden',timeout:3000});
        assert.equal(transcriptReads,previousTranscripts,'hold-only details refresh must suppress old identical transcript');
      }
      else if(mode!=='confirmed') {await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));assert.equal(await page.getByText(label,{exact:true}).count(),0);}
      assert.equal(await page.getByText(/Продолжу сам, когда/).count(),0);
      assert.deepEqual(writes,[]);
      console.log('quota wait '+mode+': PASS');
    }finally{await page.close();}
  }
}finally{await browser.close();}
