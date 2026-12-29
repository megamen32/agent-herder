// NODE_PATH pointing to Playwright; run from the checkout root.
const {chromium}=require('playwright');
const assert=require('node:assert/strict');
(async()=>{
  const server=await (await import('vite')).createServer({configFile:false,root:'src/web-ui',server:{host:'127.0.0.1'},plugins:[{name:'fixture',resolveId:id=>id==='/fixture.js'?process.cwd()+'/src/web-ui/fixture.js':null,load:id=>id.endsWith('/fixture.js')?`import React from 'react'; import {createRoot} from 'react-dom/client'; import {HumanQuestionInbox} from './human-question-inbox.tsx'; export {React,createRoot,HumanQuestionInbox}`:null}]});
  await server.listen();
  await server.transformRequest('/fixture.js');
  await server.waitForRequestsIdle();
  const browser=await chromium.launch({executablePath:process.env.CHROME});
  try {
    for(const width of [390,1280,1440]) {
      const page=await browser.newPage({viewport:{width,height:850}});
      page.setDefaultTimeout(6000);
      page.on('pageerror',console.error);
      await page.route('**/*',route=>route.request().resourceType()==='document' ? route.fulfill({contentType:'text/html',body:`<div id="root"></div>`}):route.continue());
      await page.route('**/session-sidebar.*',r=>r.fulfill({contentType:'text/javascript',body:'export const sessionAddress=()=>""'}));
      await page.goto(server.resolvedUrls.local[0]+'?page=questions&question=workflow:r:q');
      await page.evaluate(async()=>{
        let sub=null, devices=[], questions=['a','q'].map(id=>({source:'workflow',id:'workflow:r:'+id,run_id:'r',question_id:id,status:'pending',kind:'user',read_only:false,question:id==='q'?'Когда опубликовать отчёт?':'Сохранить черновик?',options:id==='q'?['Сейчас','Завтра утром']:['Да','Нет']}));
        const endpoint='https://fcm.googleapis.com/fcm/send/test';
        const reg={active:{scriptURL:'/questions-sw.js'},pushManager:{getSubscription:async()=>sub,subscribe:async options=>sub={options,endpoint,toJSON:()=>({endpoint}),unsubscribe:async()=>sub=null}}};
        Object.assign(navigator.serviceWorker,{register:async()=>reg,getRegistration:async()=>reg});
        Notification.requestPermission=async()=>'granted';
        const request=async(path,init={})=>{
          const data=JSON.parse(init.body||'{}');
          if(path.endsWith('/push'))return {available:true,applicationServerKey:btoa('\x04'+'a'.repeat(64)).replace(/=+$/,''),devices};
          if(path.endsWith('/subscriptions'))devices=init.method==='DELETE'?[]:[{name:data.name,id:'desk'}];
          if(path.endsWith('/trial'))window.trial=data.endpoint;
          if(path.endsWith('/answer'))questions=questions.filter(q=>q.question_id!==data.question_id);
          return {ok:true,id:'desk',questions};
        };
        await import('/tokens.css');await import('/design.css');
        const {React,createRoot,HumanQuestionInbox}=await import('/fixture.js');
        createRoot(document.querySelector('#root')).render(React.createElement(HumanQuestionInbox,{request}));
      });
      await page.getByText(/Включить уведомления/).click();
      await page.getByText('Прислать пробное уведомление').click();
      assert.equal(await page.evaluate(()=>window.trial),'https://fcm.googleapis.com/fcm/send/test');
      assert.match(await page.locator('article').first().innerText(),/опубликовать/);
      if(width!==1280)await page.screenshot({path:`docs/questions-${width}.png`,fullPage:true});
      await page.getByText('Сейчас',{exact:true}).click();
      await page.getByText(/Уже отвечено/).waitFor();
      assert.equal(await page.locator('article').count(),1);
      await page.close();
    }
  }finally{await browser.close();await server.close()}
})();
