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
    await assert.rejects(composer(request, deps), error => error === limited && !error.beforeClick);
  });
}

test('owned recovery draft is undone before reporting a throttled pre-click refusal', async () => {
  const witness = Symbol.for('agent-herder.chatgpt.submission');
  const editor = {value:'owned', closest: () => ({}), getAttribute: () => null};
  const limited = Object.assign(new Error('provider'), {status:429, retryAfter:'900'});
  const request = {op:'click', id:'chat', text:'owned', ticket:'one', scope:'scope', recovery:{turnId:'turn',inputItemId:'input'}};
  globalThis[witness] = {editor, target:'chat', ticket:'one', scope:'scope'};
  globalThis.document = {activeElement:editor, execCommand: command => { assert.equal(command,'undo'); editor.value=''; return true; }};
  try {
    await assert.rejects(composer(request, {validId:Boolean, sameAccount:async()=>true, activity:async()=>{throw limited;},
      exact:()=>true, surface:()=>({editor,buttons:[]})}), error => error === limited && error.beforeClick === true);
    assert.equal(editor.value,'');
  } finally { delete globalThis[witness]; delete globalThis.document; }
});
