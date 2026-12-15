import assert from 'node:assert/strict';
import {test} from 'node:test';

export function baselineCases(fixture) {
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
