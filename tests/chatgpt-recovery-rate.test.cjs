const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const source = fs.readFileSync(path.join(__dirname, '../crates/herder/src/adapters/chatgpt/composer.js'), 'utf8');
const composer = new Function(`${source}\nreturn useChatGptComposer;`)();

for (const failing of ['activity', 'readFailedBoundary']) {
  test(`recovery click preserves ${failing} rate limit without clicking`, async () => {
    const limited = Object.assign(new Error('provider'), {status: 429, retryAfter: '900'});
    const request = {op: 'click', id: 'chat', recovery: {turnId: 'turn', inputItemId: 'input'}};
    const deps = {validId: Boolean, sameAccount: async () => true, activity: async () => 'idle',
      exact: () => false, [failing]: async () => { throw limited; }};
    await assert.rejects(composer(request, deps), error => error === limited);
  });
}
