// Run from the checkout root with Playwright on NODE_PATH.
const {chromium} = require('playwright');
const assert = require('node:assert/strict');
const path = require('node:path');
const {mkdtemp, rm} = require('node:fs/promises');
const {tmpdir} = require('node:os');
const test = require('node:test');

test('question turn through the browser and the session message boundary', async () => {
  const cacheDir = await mkdtemp(path.join(tmpdir(), 'question-turn-'));
  const server = await (await import('vite')).createServer({
    configFile: false, root: 'src/web-ui', cacheDir, server: {host: '127.0.0.1', port:0, ws:false},
    plugins: [{
      name: 'question-turn-fixture', enforce: 'pre',
      resolveId: id => id === '/fixture.js' ? process.cwd()+'/src/web-ui/fixture.js' : id === 'node:crypto' ? '\0no-crypto' : null,
      load: id => id === '\0no-crypto' ? 'export const createHash=()=>null' : id.endsWith('/fixture.js') ? `
        import React from 'react';
        import {createRoot} from 'react-dom/client';
        import {HumanQuestionInbox} from './human-question-inbox.tsx';
        import {SessionQuestions} from './session-questions.tsx';
        import {createApi} from './codex-navigation.tsx';
        import './tokens.css'; import './design.css';
        const target = {hostId:'test-host', harness:'chatgpt', sessionId:'test-chat'};
        createRoot(document.querySelector('#root')).render(location.pathname === '/questions'
          ? React.createElement(HumanQuestionInbox,{request:createApi()})
          : React.createElement(SessionQuestions,{target}));` : null
    }]
  });
  await server.listen();
  let browser;
  try {
    await server.transformRequest('/fixture.js');
    await server.waitForRequestsIdle();
    browser = await chromium.launch({executablePath:process.env.CHROME});
    for (const width of [1440,390]) {
      const session = {hostId:'test-host', harness:'chatgpt', nativeSessionId:'test-chat'};
      const base = {source:'human_request', kind:'user', status:'pending', session};
      const one = {...base, id:'human_request:test:one', read_only:true, reply_in_chat:true, question:'Как назвать раздел?'};
      const two = {...one, id:'human_request:test:two', question:'Какие пункты оставить?'};
      const native = {...base, id:'human_request:test:native', read_only:false, fields:[
        {id:'answer', question:'Когда начать?', multi:false, allow_free_text:true, options:[{label:'Сегодня'}]}
      ]};
      const page = await browser.newPage({viewport:{width,height:850}});
      page.setDefaultTimeout(5000);
      let rows = [one,two,native];
      const posts = [];
      const replies = [];
      let release;
      let receipt = width === 390 ? 'unknown' : 'sent';
      const response = new Promise(resolve => { release = resolve; });
      await page.route('**/*', route => route.request().resourceType() === 'document'
        ? route.fulfill({contentType:'text/html', body:'<meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><main style="max-width:760px;margin:12px auto;padding:0 12px"><div id="root"></div></main><script type="module" src="/fixture.js"></script>'})
        : route.continue());
      await page.route('**/api/**', async route => {
        const req = route.request(), url = new URL(req.url());
        if (url.pathname === '/api/human-questions') return route.fulfill({json:{questions:rows}});
        if (url.pathname === '/api/human-questions/reply') {
          replies.push(req.postDataJSON());
          rows = rows.filter(row => row.id !== native.id);
          return route.fulfill({json:{status:'answered'}});
        }
        if (url.pathname === '/api/sessions/chatgpt/test-chat/message') {
          posts.push(req.postDataJSON());
          await response;
          if (width === 390) return route.abort('failed');
          return route.fulfill({json:{ok:true, admitted:true, inputId:posts[0].inputId}});
        }
        if (url.pathname === '/api/sessions/chatgpt/test-chat/message-status') {
          const inputId = url.searchParams.get('inputId');
          assert.equal(inputId, posts[0].inputId);
          return route.fulfill({json:{inputId, ...(receipt === 'sent' ? {admitted:true} : {admissionUnknown:true})}});
        }
        return route.fulfill({json:{available:false,notices:[]}});
      });
      const baseUrl = server.resolvedUrls.local[0];
      const draft = page.getByRole('textbox', {name:'Ваш ответ'});
      const next = page.getByRole('button', {name:'Далее', exact:true});
      const back = page.getByRole('button', {name:'Назад', exact:true});
      const save = async name => {
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
        if (process.env.QUESTION_PICTURES) await page.screenshot({path:path.join(process.env.QUESTION_PICTURES, name+'-'+width+'.png')});
      };
      await page.goto(baseUrl);
      await draft.fill('План работы');
      await next.focus();
      await page.keyboard.press('Enter');
      await page.getByText(two.question, {exact:true}).first().waitFor();
      await draft.waitFor();
      await page.locator('.session-question textarea:focus').waitFor();
      assert.match(await page.locator('.session-question').innerText(), /Без ответа.*2/s);
      await draft.fill('Сроки\nОтветственные');
      await back.click();
      assert.equal(await draft.inputValue(), 'План работы');
      await next.click();
      assert.equal(await draft.inputValue(), 'Сроки\nОтветственные');
      await save('chat');
      await page.reload();
      await draft.waitFor();
      assert.equal(await draft.inputValue(), 'План работы');
      await next.click();
      assert.equal(await draft.inputValue(), 'Сроки\nОтветственные');
      await page.goto(baseUrl+'questions');
      const message = page.locator('[id="question-human_request:test:one"]');
      assert.match(await message.getByRole('link',{name:'Открыть чат'}).getAttribute('href'), /test-chat.*test-host/);
      await message.getByRole('button',{name:'Далее'}).click();
      await save('questions');
      assert.equal(posts.length, 0);
      const send = message.getByRole('button',{name:'Отправить'});
      await send.evaluate(button => {button.click(); button.click();});
      await message.getByText('Отправляем…').waitFor();
      release();
      if (width === 390) {
        await message.getByRole('alert').waitFor();
        assert.match(await message.getByRole('alert').innerText(), /Черновик сохранён/);
        assert.equal(await message.getByRole('textbox').inputValue(), 'Сроки\nОтветственные');
        assert.equal(await send.isEnabled(), false);
        receipt = 'sent';
        await page.reload(); // reconcile the same key; do not make a second POST
      }
      await page.getByText('Ответ отправлен в чат.').waitFor();
      assert.equal(posts.length,1);
      assert.equal(posts[0].hostId,'test-host');
      assert.equal(posts[0].message,'> Как назвать раздел?\nПлан работы\n\n> Какие пункты оставить?\nСроки\nОтветственные');
      await page.reload();
      await page.getByText('Ответ отправлен в чат.').waitFor();
      assert.equal(posts.length,1);

      const picker = page.locator('article').filter({hasText:'Когда начать?'});
      await picker.getByRole('radio',{name:'Сегодня'}).check();
      assert.deepEqual(replies,[]);
      await picker.getByRole('button',{name:'Отправить'}).click();
      await page.getByText('✓ Сегодня').waitFor();
      assert.deepEqual(replies,[{id:native.id,answers:{answer:['Сегодня']}}]);
      rows = [];
      await page.getByRole('button',{name:'Обновить',exact:true}).click();
      await message.waitFor({state:'detached'});
      await page.close();
    }
  } finally { await browser?.close(); await server.close(); await rm(cacheDir,{recursive:true,force:true}); }
});
