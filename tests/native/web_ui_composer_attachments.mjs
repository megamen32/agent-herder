import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || 'playwright-core');
const root = path.resolve(process.env.BUILD_DIR || 'dist/web-static');
const origin='https://bezharness-attachment-fixture.test';
const harness='chatgpt', id='chatgpt::11111111-2222-4333-8444-555555555555', hostId='fixture-host';
const session={id,harness,hostId,title:'Fixture only',cwd:'/workspace/fixture',status:'idle',messageCount:0,meta:{}};
const target={harness,hostId,sessionId:id};
const file={id:'a'.repeat(64),url:'/api/session-files/'+'a'.repeat(64),kind:'file',fileName:'fixture.txt',mimeType:'text/plain',bytes:7};
const browser=await chromium.launch({executablePath:process.env.HERDER_FIXTURE_CHROMIUM});
for(const initial of ['foreign','unavailable','supported','delivered']){
  const page=await browser.newPage({viewport:{width:1363,height:820}});
  page.setDefaultTimeout(15000);
  let state=initial, detailsReads=0;
  const posts=[];
  try{
    await page.context().route('**/*',async route=>{
      const url=new URL(route.request().url()),method=route.request().method();
      if(url.origin!==origin)return route.abort();
      if(url.pathname==='/')return route.fulfill({contentType:'text/html',body:await fs.readFile(path.join(root,'index.html'))});
      if(url.pathname.startsWith('/assets/'))return route.fulfill({path:path.join(root,url.pathname)});
      if(method==='POST'){
        posts.push({path:url.pathname,body:route.request().postDataJSON()});
        return url.pathname==='/api/session-files'?route.fulfill({json:file}):initial==='delivered'&&url.pathname.endsWith('/message')?route.fulfill({json:{ok:true,admitted:true,inputId:route.request().postDataJSON().inputId,receipt:{outcome:'confirmed'}}}):route.fulfill({status:422,json:{error:'fixture: attachment delivery not supported'}});
      }
      if(url.pathname==='/api/fleet/hosts')return route.fulfill({json:{hosts:[],complete:true,defaultHostId:hostId,scopeKey:'fixture'}});
      if(url.pathname==='/api/fleet/inventory')return route.fulfill({json:{hosts:[],pages:[],scopeKey:'fixture'}});
      if(url.pathname==='/api/adapters')return route.fulfill({json:{adapters:[{id:harness,active:true,capabilities:{imageInput:true,fileInput:true}}]}});
      if(url.pathname.startsWith('/api/sessions/')&&url.pathname.endsWith('/details')){
        detailsReads++;
        const attachmentDelivery={instanceRef:"fixture-instance",sessionRef:"fixture-ref",maxBytes:2*1024*1024,maxFiles:16,target:state==='foreign'?{...target,hostId:'other-fixture-host'}:target,available:state!=='unavailable',imageInput:state!=='unavailable',fileInput:state!=='unavailable',reason:state==='unavailable'?'attachment_delivery_not_ported':null};
        return route.fulfill({json:{session,messages:[],attachmentDelivery}});
      }
      return route.fulfill({json:{sessions:[session],total:1,applied:{},hosts:[],machines:[],jobs:[],items:[],messages:[],projects:[],choices:[],requests:[],overview:[],adapters:[]}});
    });
    await page.goto(origin+'/#/session/'+encodeURIComponent(harness+':'+id));
    const composer=page.locator('form.composer textarea').first();
    await composer.waitFor();
    await page.getByRole('button',{name:'Добавить',exact:true}).click();
    const menu=page.getByRole('menu',{name:'Действия с сообщением'});
    await menu.waitFor();
    if(initial!=='supported'&&initial!=='delivered'){
      assert.equal(await menu.getByRole('menuitem',{name:/Изображение|Файл/}).count(),0,'global harness capabilities must not enable unsupported or foreign attachments');
      assert.deepEqual(posts,[]);
    }else{
      assert.equal(await menu.getByRole('menuitem',{name:/^Файл/}).count(),1,'the explicitly supported exact session offers files');
      if(initial==='delivered') {
        assert.match(await menu.getByRole('menuitem',{name:/^Файл/}).innerText(), /до 2 МБ суммарно/);
        await page.locator('input[aria-label="Прикрепить файл"]').setInputFiles({name:'too-big.txt',mimeType:'text/plain',buffer:Buffer.alloc(2*1024*1024+1)});
        await page.getByRole('alert').filter({hasText:/2 МБ/}).waitFor();
        assert.equal(posts.length,0,'oversized selection does not upload');
      }
      await page.locator('input[aria-label="Прикрепить файл"]').setInputFiles({name:'fixture.txt',mimeType:'text/plain',buffer:Buffer.from('fixture')});
      await page.getByText('fixture.txt',{exact:false}).first().waitFor();
      await composer.fill('Не терять этот черновик');
      if(initial==='delivered'){
        assert.equal(posts[0].body.hostId,hostId,'the upload carries the selected host');assert.equal(posts[0].body.instanceRef,'fixture-instance');assert.equal(posts[0].body.sessionRef,'fixture-ref');
        const before=detailsReads;
        await page.waitForResponse(response=>new URL(response.url()).pathname.endsWith('/details'),{timeout:20000});
        assert.ok(detailsReads>before,'same owner was refreshed');
        await page.getByRole('button',{name:'Отправить сообщение',exact:true}).click();
        await page.waitForFunction(()=>document.querySelector('form.composer textarea')?.value==='');
        const deliveries=posts.filter(p=>p.path.endsWith('/message'));
        assert.equal(deliveries.length,1);
        assert.deepEqual(deliveries[0].body.attachmentIds,[file.id]);
        assert.equal(deliveries[0].body.hostId,hostId);
        console.log('delivered: aggregate limit, exact owner refresh, synthetic message attachment passed');
        continue;
      }
      state='unavailable';
      const before=detailsReads;
      await page.waitForFunction(()=>!document.querySelector('input[aria-label="Прикрепить файл"]') && !document.querySelector('form.composer textarea')?.disabled,undefined,{timeout:20000});
      assert.ok(detailsReads>before,'fresh unavailable description was applied');
      await page.getByRole('button',{name:'Отправить сообщение',exact:true}).click();
      await page.getByText(/вложения.*не поддерживаются|передача вложений недоступна/i).first().waitFor();
      assert.equal(await composer.inputValue(),'Не терять этот черновик');
      assert.ok(await page.getByText('fixture.txt',{exact:false}).first().isVisible());
      assert.equal(posts.filter(p=>p.path.endsWith('/message')).length,0,'no 422 send, no silent attachment drop');
    }
    console.log(initial+': exact attachment delivery gate fixture passed');
  }catch(error){console.error(JSON.stringify({initial,detailsReads,posts,body:(await page.locator('body').innerText()).slice(-1800),draft:await page.locator('form.composer textarea').inputValue().catch(()=>null)}));throw error;}finally{await page.context().close();}
}
await browser.close();
