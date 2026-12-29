// Browser smoke for the built web UI; it uses only local assets and mocked APIs.
// Run from the repository root after building web-static. As for the native
// browser fixture, PLAYWRIGHT_MODULE can be an absolute playwright-core index.mjs.
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || 'playwright-core');
const origin = 'http://bezharness-fixture.test';
(async()=>{
 const browser=await chromium.launch({executablePath:process.env.HERDER_FIXTURE_CHROMIUM});
 try {
  const failures=[];
  for(const width of [1440,1024,390,314]){
   const page=await browser.newPage({viewport:{width,height:800}});
   await page.route('**/*',async r=>{
    const url=new URL(r.request().url()), p=url.pathname;
    if(url.origin!==origin) return r.abort();
    const assets=path.resolve(process.env.BUILD_DIR || "dist/web-static");
    if(p==='/') return r.fulfill({contentType:'text/html',body:await fs.readFile(path.join(assets,'index.html'))});
    if(p.startsWith('/assets/')) return r.fulfill({path:path.join(assets,p)});
    if(p.includes('/fleet/chats')||p==='/api/sessions') return r.fulfill({json:{sessions:[],applied:{},total:0}});
    return r.fulfill({json:{hosts:[],machines:[],sessions:[],jobs:[],items:[],choices:[],requests:[],projects:[],overview:[],adapters:[]}});
   });
   await page.goto(origin+'/');
   await page.locator('.codex-navigation').waitFor();
   const metrics=await page.locator('.codex-navigation-items').evaluate(list=>({
    navOverflow:list.scrollWidth>list.clientWidth,
    links:[...list.children].filter(e=>e.getClientRects().length).map(e=>{
     const span=e.querySelector('.nav-label');
     return {left:e.getBoundingClientRect().left,label:span.textContent,visible:!!span.getClientRects().length,
      fits:span.getBoundingClientRect().right<=e.getBoundingClientRect().right&&span.scrollWidth<=span.clientWidth+1};
    })
   }));
   try {
    assert.equal(metrics.navOverflow,false);
    assert.ok(metrics.links.every(l=>l.visible&&l.fits));
    if(width>900){
     assert.equal(metrics.links.length,14);
     assert.ok(metrics.links.some(link=>link.label==='Вопросы'));
    } else {
     assert.deepEqual(metrics.links.sort((a,b)=>a.left-b.left).map(l=>l.label),['Чаты','Вопросы','Новый чат','Дела','Ещё']);
     await page.getByRole('button',{name:'Ещё',exact:true}).click();
     await page.locator('.chat-menu').getByRole('link',{name:'Процессы'}).waitFor();
     await page.locator('.chat-menu').getByRole('link',{name:'Журнал'}).click();
     await page.getByRole('heading',{name:'Журнал',level:1}).waitFor();
    }
    console.log(width+'px: labeled navigation fits');
   } catch(e){failures.push(width+'px: '+JSON.stringify(metrics)+' '+e.message);}
   await page.close();
  }
  assert.deepEqual(failures,[]);
 } finally {await browser.close();}
})().catch(e=>{console.error(e.message);process.exitCode=1;});
