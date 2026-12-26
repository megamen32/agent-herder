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
for(const initial of ['foreign','unavailable','supported','delivered','photo','png']){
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
        if(['photo','png'].includes(initial)&&url.pathname==='/api/session-images'){
          const body=route.request().postDataJSON(),bytes=Buffer.from(body.dataBase64,'base64').length;
          return route.fulfill({json:{...file,id:'b'.repeat(64),url:'/api/session-images/'+'b'.repeat(64),kind:'image',fileName:body.fileName,mimeType:body.mimeType,bytes}});
        }
        if(['photo','png'].includes(initial)&&url.pathname==='/api/session-files')return route.fulfill({json:{...file,bytes:Buffer.from(route.request().postDataJSON().dataBase64,'base64').length}});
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
    if(initial!=='supported'&&initial!=='delivered'&&initial!=='photo'&&initial!=='png'){
      assert.equal(await menu.getByRole('menuitem',{name:/Изображение|Файл/}).count(),0,'global harness capabilities must not enable unsupported or foreign attachments');
      assert.deepEqual(posts,[]);
    }else{
      assert.equal(await menu.getByRole('menuitem',{name:/^Файл/}).count(),1,'the explicitly supported exact session offers files');
      if(initial==='png'){
        const raw=await page.evaluate(async()=>{
          const canvas=document.createElement('canvas');canvas.width=2400;canvas.height=1600;
          const ctx=canvas.getContext('2d'),data=ctx.createImageData(canvas.width,canvas.height);
          let seed=0x56789abc;
          for(let i=0;i<data.data.length;i+=4){seed^=seed<<13;seed^=seed>>>17;seed^=seed<<5;data.data[i]=seed&255;data.data[i+1]=(seed>>>8)&255;data.data[i+2]=(seed>>>16)&255;data.data[i+3]=255;}
          ctx.putImageData(data,0,0);ctx.clearRect(0,0,500,500);ctx.fillStyle='red';ctx.fillRect(1900,1100,500,500);
          const blob=await new Promise(resolve=>canvas.toBlob(resolve,'image/png'));
          return new Promise(resolve=>{const reader=new FileReader();reader.onload=()=>resolve(String(reader.result).split(',')[1]);reader.readAsDataURL(blob);});
        });
        const png=Buffer.from(raw,'base64');assert.ok(png.length>2*1024*1024&&png.length<16*1024*1024);
        await page.locator('input[aria-label="Прикрепить файл"]').setInputFiles({name:'fixture.txt',mimeType:'text/plain',buffer:Buffer.alloc(400*1024,65)});
        await page.getByText('fixture.txt',{exact:false}).first().waitFor();
        await composer.fill('Черновик остаётся');
        await page.locator('input[aria-label="Прикрепить изображение"]').setInputFiles({name:'screenshot.png',mimeType:'image/png',buffer:png});
        await page.getByText(/Фото уменьшено до .* МБ/).waitFor();
        const uploads=posts.filter(p=>p.path==='/api/session-images');assert.equal(uploads.length,1);
        assert.equal(uploads[0].body.fileName,'screenshot.jpg');assert.equal(uploads[0].body.mimeType,'image/jpeg');
        const compressed=Buffer.from(uploads[0].body.dataBase64,'base64');assert.ok(compressed.length+400*1024<=2*1024*1024);
        const evidence=await page.evaluate(async base64=>{
          const blob=await (await fetch('data:image/jpeg;base64,'+base64)).blob();
          const bitmap=await createImageBitmap(blob);const canvas=document.createElement('canvas');canvas.width=bitmap.width;canvas.height=bitmap.height;
          const ctx=canvas.getContext('2d');ctx.drawImage(bitmap,0,0);
          return {width:bitmap.width,height:bitmap.height,white:[...ctx.getImageData(30,30,1,1).data].slice(0,3),red:[...ctx.getImageData(bitmap.width-30,bitmap.height-30,1,1).data].slice(0,3)};
        },uploads[0].body.dataBase64);
        assert.ok(evidence.width>evidence.height&&Math.max(evidence.width,evidence.height)<=2000,JSON.stringify(evidence));
        assert.ok(evidence.white.every(v=>v>245)&&evidence.red[0]>220&&evidence.red[1]<35,JSON.stringify(evidence));
        assert.equal(await composer.inputValue(),'Черновик остаётся');
        assert.equal(posts.filter(p=>p.path.endsWith('/message')).length,0);
        console.log(JSON.stringify({png:'transparent fixture PASS',originalBytes:png.length,uploadedBytes:compressed.length,existingBytes:400*1024,...evidence}));
        continue;
      }
      if(initial==='photo'){
        // Entirely generated JPEG, no real photo or provider. The four corner
        // markers distinguish rotation from a mere portrait-size resize.
        const raw=await page.evaluate(async()=>{
          const canvas=document.createElement('canvas');canvas.width=3200;canvas.height=2400;
          const ctx=canvas.getContext('2d'),data=ctx.createImageData(canvas.width,canvas.height);
          let seed=0x12345678;
          for(let i=0;i<data.data.length;i+=4){seed^=seed<<13;seed^=seed>>>17;seed^=seed<<5;data.data[i]=seed&255;data.data[i+1]=(seed>>>8)&255;data.data[i+2]=(seed>>>16)&255;data.data[i+3]=255;}
          ctx.putImageData(data,0,0);
          for(const [color,x,y] of [['red',0,0],['lime',2800,0],['blue',0,2000],['yellow',2800,2000]]){
            ctx.fillStyle=color;ctx.fillRect(x,y,400,400);
          }
          for(const quality of [0.88,0.90,0.92,0.94,0.96]){
            const blob=await new Promise(resolve=>canvas.toBlob(resolve,'image/jpeg',quality));
            if(blob.size>=5*1024*1024&&blob.size<=6*1024*1024){
              return await new Promise(resolve=>{const reader=new FileReader();reader.onload=()=>resolve(String(reader.result).split(',')[1]);reader.readAsDataURL(blob);});
            }
          }
          throw Error('synthetic JPEG size not in 5–6 MiB');
        });
        const jpeg=Buffer.from(raw,'base64');
        const exif=Buffer.from('45786966000049492a0008000000010012010300010000000600000000000000','hex');
        const header=Buffer.alloc(4);header[0]=0xff;header[1]=0xe1;header.writeUInt16BE(exif.length+2,2);
        const oriented=Buffer.concat([jpeg.subarray(0,2),header,exif,jpeg.subarray(2)]);
        assert.ok(oriented.length>=5*1024*1024&&oriented.length<=6*1024*1024);
        await page.locator('input[aria-label="Прикрепить файл"]').setInputFiles({name:'fixture.txt',mimeType:'text/plain',buffer:Buffer.alloc(400*1024,65)});
        await page.getByText('fixture.txt',{exact:false}).first().waitFor();
        await composer.fill('Черновик остаётся');
        await page.locator('input[aria-label="Прикрепить изображение"]').setInputFiles({name:'oriented.jpg',mimeType:'image/jpeg',buffer:oriented});
        await page.getByText(/Фото уменьшено до .* МБ/).waitFor();
        const uploads=posts.filter(p=>p.path==='/api/session-images');
        assert.equal(uploads.length,1);
        const compressed=Buffer.from(uploads[0].body.dataBase64,'base64');
        assert.ok(compressed.length+400*1024<=2*1024*1024);
        assert.equal(uploads[0].body.hostId,hostId);
        const evidence=await page.evaluate(async base64=>{
          const blob=await (await fetch('data:image/jpeg;base64,'+base64)).blob();
          const bitmap=await createImageBitmap(blob,{imageOrientation:'from-image'});
          const canvas=document.createElement('canvas');canvas.width=bitmap.width;canvas.height=bitmap.height;
          const ctx=canvas.getContext('2d');ctx.drawImage(bitmap,0,0);
          const pixel=(x,y)=>[...ctx.getImageData(x,y,1,1).data].slice(0,3);
          return {width:bitmap.width,height:bitmap.height,topLeft:pixel(30,30),topRight:pixel(bitmap.width-30,30),bottomLeft:pixel(30,bitmap.height-30),bottomRight:pixel(bitmap.width-30,bitmap.height-30)};
        },uploads[0].body.dataBase64);
        assert.ok(evidence.height>evidence.width&&Math.max(evidence.height,evidence.width)<=2000,JSON.stringify(evidence));
        const [blue,red,yellow,green]=[evidence.topLeft,evidence.topRight,evidence.bottomLeft,evidence.bottomRight];
        assert.ok(blue[2]>220&&blue[0]<35&&red[0]>220&&red[2]<35&&yellow[0]>220&&yellow[1]>220&&green[1]>220&&green[0]<35,JSON.stringify(evidence));
        assert.equal(await composer.inputValue(),'Черновик остаётся');
        assert.equal(posts.filter(p=>p.path.endsWith('/message')).length,0);
        console.log(JSON.stringify({photo:'oriented fixture PASS',originalBytes:oriented.length,uploadedBytes:compressed.length,existingBytes:400*1024,...evidence}));
        continue;
      }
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
  }catch(error){console.error(JSON.stringify({initial,detailsReads,posts:posts.map(p=>({path:p.path,bytes:p.body?.dataBase64?.length??null})),body:(await page.locator('body').innerText()).slice(-1800),draft:await page.locator('form.composer textarea').inputValue().catch(()=>null)}));throw error;}finally{await page.context().close();}
}
await browser.close();
