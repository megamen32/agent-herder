// NODE_PATH pointing to Playwright; run from the checkout root.
const {chromium}=require('playwright');
const assert=require('node:assert/strict');
(async()=>{
  const server=await (await import('vite')).createServer({configFile:false,root:'src/web-ui',server:{host:'127.0.0.1'},plugins:[{name:'fixture',enforce:'pre',resolveId:id=>id==='/fixture.js'?process.cwd()+'/src/web-ui/fixture.js':id==='node:crypto'?'\0no-crypto':null,load:id=>id==='\0no-crypto'?'export const createHash=()=>null':id.endsWith('/fixture.js')?`import React from 'react'; import {createRoot} from 'react-dom/client'; import {HumanQuestionInbox} from './human-question-inbox.tsx'; import {SessionQuestions} from './session-questions.tsx'; export {React,createRoot,HumanQuestionInbox,SessionQuestions}`:null}]});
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
      await page.goto(server.resolvedUrls.local[0]+'questions?question=workflow:r:q');
      await page.evaluate(async()=>{
        // Rows in the common shape GET /api/human-questions returns.
        const field=(id,question,options,extra={})=>({id,question,options,multi:false,allow_free_text:false,...extra});
        let sub=null, devices=[], replies=[], questions=[
          {source:'opencode',id:'opencode:aa:form',status:'pending',kind:'user',read_only:false,title:'Черновик статьи',
            session:{hostId:'internal-host-id',harness:'opencode',nativeSessionId:'internal-session-id'},
            fields:[field('q0','Что сохранить?',[{label:'Текст'},{label:'Картинки'}],{multi:true}),field('q1','Куда?',[{label:'Диск'}])]},
          {source:'workflow',id:'workflow:r:q',status:'pending',kind:'user',read_only:false,title:'Месячный отчёт',
            fields:[field('answer','Когда опубликовать отчёт?',[{label:'Сейчас',description:'Отчёт уйдёт подписчикам сразу'},{label:'Завтра утром',description:'В 09:00 по Москве'}],{allow_free_text:true})]}];
        const endpoint='https://fcm.googleapis.com/fcm/send/test';
        const reg={active:{scriptURL:'/questions-sw.js'},pushManager:{getSubscription:async()=>sub,subscribe:async options=>sub={options,endpoint,toJSON:()=>({endpoint}),unsubscribe:async()=>sub=null}}};
        Object.assign(navigator.serviceWorker,{register:async()=>reg,getRegistration:async()=>reg});
        Notification.requestPermission=async()=>'granted';
        const request=async(path,init={})=>{
          const data=JSON.parse(init.body||'{}');
          if(path.endsWith('/push'))return {available:true,applicationServerKey:btoa('\x04'+'a'.repeat(64)).replace(/=+$/,''),devices};
          if(path.endsWith('/subscriptions'))devices=init.method==='DELETE'?[]:[{name:data.name,id:'desk'}];
          if(path.endsWith('/trial'))window.trial=data.endpoint;
          if(path.endsWith('/reply')){replies.push(data);window.replies=replies;const open=questions.some(q=>q.id===data.id);questions=questions.filter(q=>q.id!==data.id);return {ok:open,status:open?'answered':'already_closed'};}
          return {ok:true,id:'desk',questions,partial:true,failed_sources:['codex:internal-source-id']};
        };
        await import('/tokens.css');await import('/design.css');
        const {React,createRoot,HumanQuestionInbox}=await import('/fixture.js');
        createRoot(document.querySelector('#root')).render(React.createElement(HumanQuestionInbox,{request}));
      });
      await page.getByText(/Включить уведомления/).click();
      await page.getByText('Прислать пробное уведомление').click();
      assert.equal(await page.evaluate(()=>window.trial),'https://fcm.googleapis.com/fcm/send/test');
      // The question from the notification comes first; selection is not a send.
      assert.match(await page.locator('article').first().innerText(),/опубликовать/);
      const tap=page.locator('.question-tap',{hasText:'Сейчас'});
      assert.match(await tap.innerText(),/подписчикам сразу/);
      assert.ok((await tap.boundingBox()).height>=44);
      // Internal addresses route the chat link but are not rendered as copy.
      assert.equal(await page.getByText('OpenCode',{exact:true}).count(),1);
      assert.equal(await page.getByRole('link',{name:'Открыть чат'}).count(),1);
      assert.match(await page.locator('.question-inbox').innerText(),/Пока не ответили: Codex/);
      assert.doesNotMatch(await page.locator('.question-inbox').innerText(),/internal-(host|session|source)-id/);
      // Several fields keep the form with radio/checkboxes.
      assert.equal(await page.locator('article').nth(1).locator('input[type=checkbox]').count(),2);
      if(process.env.UPDATE_LEGACY_QUESTION_PICTURES && width!==1280)await page.screenshot({path:`docs/questions-${width}.png`,fullPage:true});
      await tap.click();
      assert.equal(await page.evaluate(()=>window.replies),undefined);
      await page.locator('article').first().getByRole('button',{name:'Отправить'}).click();
      await page.locator('.question-result',{hasText:'✓ Сейчас'}).waitFor();
      assert.deepEqual(await page.evaluate(()=>window.replies),[{id:'workflow:r:q',answers:{answer:['Сейчас']}}]);
      assert.equal(await page.locator('article').count(),1);
      if(process.env.UPDATE_LEGACY_QUESTION_PICTURES && width!==1280)await page.screenshot({path:`docs/questions-${width}-answered.png`,fullPage:true});
      // In chat, a proved rejection keeps the draft and allows correction.
      await page.evaluate(async()=>{
        const {React,createRoot,SessionQuestions}=await import('/fixture.js');
        const target={hostId:'h',harness:'opencode',sessionId:'s'};
        const row=(id,sessionId)=>({source:'opencode',id,status:'pending',kind:'user',read_only:false,title:'T',session:{hostId:'h',harness:'opencode',nativeSessionId:sessionId},
          fields:[{id:'q0',question:'Какой цвет выбрать для '+id+'?',multi:false,allow_free_text:true,options:[{label:'Синий',description:'Спокойный, хорошо читается'},{label:'Красный'}]}]});
        let rows=[row('one','s'),row('foreign','other')];
        const request=async(path)=>{
          if(!path.endsWith('/reply'))return {questions:rows,partial:true,failed_sources:['codex:h:i']};
          const status=await new Promise(done=>{window.finish=done;});
          if(status==='invalid')throw new Error('invalid_question_answer');
          if(status==='answered')rows=[];
          return {status};
        };
        document.body.innerHTML='<div id="chat" style="max-width:760px;margin:auto;padding:12px"></div>';
        createRoot(document.querySelector('#chat')).render(React.createElement(SessionQuestions,{target,request}));
      });
      const chat=page.locator('.session-question'), blue=chat.locator('.question-tap',{hasText:'Синий'}), red=chat.locator('.question-tap',{hasText:'Красный'});
      await blue.waitFor();
      assert.ok(!(await chat.innerText()).includes('foreign'),'only this chat');
      if(process.env.UPDATE_LEGACY_QUESTION_PICTURES && width!==1280)await page.screenshot({path:`docs/questions-chat-${width}.png`});
      await chat.getByRole('textbox',{name:'Ваш ответ'}).fill('Лазурный');
      const send=chat.getByRole('button',{name:'Отправить'});
      await send.click();
      await chat.getByText('Отправляем…').waitFor();
      await page.evaluate(()=>window.finish('invalid'));
      await chat.getByRole('alert').waitFor();
      assert.equal(await chat.getByRole('textbox',{name:'Ваш ответ'}).inputValue(),'Лазурный');
      await red.click();
      await send.click();
      await chat.getByText('Отправляем…').waitFor();
      await page.evaluate(()=>window.finish('answered'));
      await chat.locator('.question-result',{hasText:'✓ Красный'}).waitFor();
      assert.equal(await chat.locator('button').count(),0);
      await page.close();
    }
  }finally{await browser.close();await server.close()}
})();
