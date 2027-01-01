import assert from 'node:assert/strict';
import {test} from 'node:test';

export function activityCases(fixture) {
  test('native explicit generation state resolves async status four without inventory', async t => {
    const {page, call} = await fixture(t, 'old');
    await page.evaluate(() => {
      history.replaceState({}, '', '/c/other');
      window.inventoryReads = window.detailReads = 0;
      const original = fetch;
      window.fetch = async (...args) => {
        const url = new URL(args[0], location.origin);
        if (url.pathname === '/backend-api/conversations') {
          inventoryReads++;
          return new Response('{}', {status: 429});
        }
        if (url.pathname === '/backend-api/conversations/old') detailReads++;
        return original(...args);
      };
    });
    for (const [generating, status, expected] of [[true, 4, 'busy'], [false, 4, 'idle'], [false, 3, 'busy']]) {
      await page.evaluate(({generating, status}) => {
        chats.old.async_status = status;
        chats.old.is_generating = generating;
      }, {generating, status});
      const result = await call('activity');
      assert.equal(result.error, undefined);
      assert.equal(result.value.activity, expected);
    }
    assert.deepEqual(await page.evaluate(() => [inventoryReads, detailReads]), [0, 3]);
  });

  test('native status four alone stays unknown and an exact Stop dominates native idle', async t => {
    const {page, call} = await fixture(t, 'old');
    await page.evaluate(() => {
      chats.old.async_status = inventory[0].async_status = 4;
      history.replaceState({}, '', '/c/other');
    });
    assert.equal((await call('activity')).value.activity, 'unknown');
    await page.evaluate(() => {
      history.replaceState({}, '', '/c/old');
      chats.old.is_generating = false;
      document.querySelector('form').insertAdjacentHTML('beforeend',
        '<button type="button" aria-label="Остановить">Stop</button>');
    });
    assert.equal((await call('activity')).value.activity, 'busy');
  });

  test('Stop appearing during a native activity read overrides its idle result', async t => {
    const {page, call} = await fixture(t, 'old');
    await page.evaluate(() => {
      document.querySelector('textarea').remove();
      chats.old.async_status = 4;
      chats.old.is_generating = false;
      const original = fetch;
      window.fetch = async (...args) => {
        if (new URL(args[0], location.origin).pathname === '/backend-api/conversations/old') {
          document.querySelector('form').insertAdjacentHTML('beforeend',
            '<button type="button" aria-label="Остановить">Stop</button>');
        }
        return original(...args);
      };
    });
    assert.equal((await call('activity')).value.activity, 'busy');
  });
}
