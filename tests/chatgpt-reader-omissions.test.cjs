const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const dir = path.join(__dirname, '../crates/herder/src/adapters/chatgpt');
const native = fs.readFileSync(path.join(dir, 'native.js'), 'utf8');
const generator = native.slice(native.indexOf('  function* newestFirst('), native.indexOf('  const partText ='));
const fail = () => { throw new Error('invalid mapping'); };
const newestFirst = new Function('fail', `${generator}; return newestFirst;`)(fail);
const read = new Function(fs.readFileSync(path.join(dir, 'read.js'), 'utf8') + '\nreturn readChatGpt;')();
const deps = data => ({ conversation: async () => data, newestFirst, messageText: m => m.text,
  publicMessage: m => !!m && m.author.role === 'user', filesOf: () => [], sameAccount: async () => true, fail });
const item = id => ({id, author: {role: 'user'}, text: '/autopilot off'});

test('side branches do not mark a fully read active branch omitted', async () => {
  const mapping = {root: {parent: null, message: item('root')}, tip: {parent: 'root', message: item('tip')}};
  for (let i = 0; i < 1100; i++) mapping[`other${i}`] = {parent: 'root', message: item(`other${i}`)};
  const result = await read({op:'read', id:'c'}, deps({mapping, current_node:'tip'}));
  assert.equal(result.omitted, false);
  assert.deepEqual(result.messages.map(m => m.id), ['root', 'tip']);
});

test('active branch traversal limit reports omitted even for invisible nodes', async () => {
  const mapping = {};
  for (let i = 0; i < 1025; i++) mapping[`n${i}`] = {parent: i ? `n${i-1}` : null, message: null};
  const result = await read({op:'read', id:'c'}, deps({mapping, current_node:'n1024'}));
  assert.equal(result.omitted, true);
});
