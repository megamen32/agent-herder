import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {test} from 'node:test';

export function renderedFixture({fixture, native, read, composerOperation, scope, text}) {
  test('partial inventory and throttled history: one click, same-tab receipt and reply', async t => {
    const {page, call} = await fixture(t);
    const rendered = await readFile(new URL('rendered.js', import.meta.url), 'utf8');
    const run = (op, args) => page.evaluate(`(() => {${rendered}\nreturn (${native})(${op === 'read' ? read : composerOperation},${JSON.stringify({op,scope,text,...args})})})()`);
    await page.evaluate(() => {
      const fetch = window.fetch;
      window.fetch = path => path.includes('conversations?')
        ? Response.json({items:inventory,total:150}) : fetch(path);
      document.querySelector('form').addEventListener('submit', () => {
        history.replaceState({}, '', '/c/local-chatgpt%3Aee3dcb56-e8f5-425a-9c1a-4a048e2e2996');
        history.replaceState({}, '', '/c/new-chat');
      });
    });
    const ticket = 'attempt';
    const before = (await call('baseline',{ticket})).value;
    assert.equal((await call('fill',{ticket,text})).value,true);
    assert.equal((await call('click',{ticket})).value,true);
    await page.evaluate(() => {
      const fetch = window.fetch;
      window.restoreHistory = () => { window.fetch = fetch; };
      window.fetch = path => { if (path.includes('backend-api')) throw Error('unexpected history read'); return fetch(path); };
      document.body.insertAdjacentHTML('beforeend', `<main>
        <div data-accepted-prompt-id="prompt" data-chatgpt-search-message-ids="prompt"><div data-user-message-bubble><div data-thread-reading-passage>same prompt</div></div></div>
        <div data-response-body="reply"><div data-response-annotation-conversation="local-chatgpt:ee3dcb56-e8f5-425a-9c1a-4a048e2e2996"><div data-dil-response data-dil-message-id="reply">answer</div></div></div></main>`);
    });
    assert.deepEqual((await run('receipt',{id:null,before,ticket,renderOnly:true})).value,{id:'new-chat',messageId:'prompt'});
    const partial = (await run('read',{id:'new-chat',renderOnly:true})).value;
    assert.equal(partial.messages[1].text,'answer');
    assert.equal(partial.omitted,true);
    await page.evaluate(() => {
      window.restoreHistory();
      window.chats['new-chat'] = {conversation_id:'new-chat', messages:[
        {id:'prompt', author:{role:'user'}, content:{parts:['same prompt']}, create_time:1},
        {id:'reply', author:{role:'assistant'}, content:{parts:['answer']}, create_time:2},
        {id:'next', author:{role:'user'}, content:{parts:['follow-up']}, create_time:3},
      ]};
    });
    const full = (await run('read',{id:'new-chat'})).value;
    assert.equal(full.omitted,false);
    assert.equal(full.contiguous_tail_start,'prompt');
    const cursor = full.messages.findIndex(m => m.id === partial.messages[1].id);
    assert.equal(cursor,1);
    assert.equal(full.messages[cursor+1].id,'next');
    assert.equal(await page.evaluate(()=>clicks),1);
  });
}
