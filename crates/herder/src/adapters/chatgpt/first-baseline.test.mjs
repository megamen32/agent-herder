import assert from 'node:assert/strict';
import {test} from 'node:test';

export function baselineCases(fixture) {
  test('conversation list preserves native titles, not the page title', async t => {
    const {page, call} = await fixture(t);
    await page.evaluate(() => { inventory[0].title = 'My conversation'; });
    assert.deepEqual((await call('list', {limit: 10, titles: true})).value, [['old', 'My conversation']]);
  });
  for (const scenario of ['old outside 100', 'parallel manual', 'missing known', 'stale witness', 'partial matching']) {
    test(`first conversation binding: ${scenario}`, async t => {
      const {page, call} = await fixture(t);
      const ticket = 'first-binding';
      await page.evaluate(() => {
        inventory = Array.from({length:100}, (_, i) => ({id:`old-${i}`}));
        const original = fetch;
        window.fetch = async path => new URL(path,location.href).pathname === '/backend-api/conversations'
          ? Response.json({items:inventory,total:150}) : original(path);
      });
      assert.deepEqual((await call('baseline', {ticket})).value, []);
      assert.equal((await call('fill', {ticket})).value, true);
      assert.equal((await call('click', {ticket})).value, true);
      await page.evaluate(scenario => {
        const w = globalThis[Symbol.for('agent-herder.chatgpt.submission')];
        const time = Date.now()/1000;
        inventory.pop(); inventory.unshift({id:'candidate',create_time:time-(scenario==='old outside 100'?86400:0)});
        chats.candidate = {conversation_id:'candidate',messages:[{id:'input-id',author:{role:'user'},
          content:{parts:['same prompt']},create_time:time}]};
        history.replaceState({}, '', '/c/candidate');
        if (scenario === 'missing known') delete w.known;
        if (scenario === 'stale witness') w.route = 'previous';
        const user = scenario === 'parallel manual' ? 'other-id' : 'input-id';
        document.body.insertAdjacentHTML('beforeend', `<main><div data-accepted-prompt-id="${user}"><div data-user-message-bubble><div data-thread-reading-passage>same prompt</div></div></div></main>`);
      },scenario);
      if (['missing known','stale witness'].includes(scenario)) assert.equal((await call('witness',{ticket})).value, null);
      const result = await call('receipt', {ticket,before:[]});
      if (scenario === 'partial matching') assert.equal(result.value?.messageId, 'input-id');
      else assert.equal(result.error, 'preflight');
      assert.equal(await page.evaluate(() => clicks), 1);
    });
  }
  for (const mode of ['paused', '429', 'offline', 'stale', 'wrong text']) {
    test(`first send without inventory: ${mode}`, async t => {
      const {page, call} = await fixture(t);
      await page.evaluate(mode => {
        const original = window.fetch;
        window.lists = 0;
        window.fetch = async path => {
          if (new URL(path, location.origin).pathname !== '/backend-api/conversations') return original(path);
          lists++;
          if (mode === '429') return new Response(null, {status:429, headers:{'Retry-After':'780'}});
          throw new TypeError('offline');
        };
        document.querySelector('form').addEventListener('submit', () => {
          chats.fresh = {conversation_id:'fresh', messages:[{id:'user-new', author:{role:'user'},
            content:{parts:[mode === 'wrong text' ? 'other' : 'same prompt']},
            create_time:Date.now()/1000 - (mode === 'stale' ? 600 : 0)}]};
          history.replaceState({}, '', '/c/fresh');
        });
      }, mode);
      const result = await call('baseline', {gateDenied:mode === 'paused'});
      assert.deepEqual(result.value, []);
      assert.equal(result.warning, 'chatgpt_baseline_unavailable');
      if (mode === '429') assert.equal(result.retryAfter, '780');
      assert.equal((await call('fill')).value, true);
      assert.equal((await call('click')).value, true);
      const receipt = await call('receipt', {before:[]});
      if (['stale','wrong text'].includes(mode)) assert.equal(receipt.error, 'preflight');
      else assert.deepEqual(receipt.value, {id:'fresh',messageId:'user-new'});
      assert.deepEqual(await page.evaluate(() => [clicks,lists]), [1,mode === 'paused' ? 0 : 1]);
    });
  }
}
