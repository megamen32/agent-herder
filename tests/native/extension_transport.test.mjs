import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { test } from 'node:test';
import { providers } from '../../integrations/chrome/agent-herder/connection.js';

const dispatch = readFileSync(new URL('../../integrations/chrome/agent-herder/site-dispatch.js', import.meta.url), 'utf8');
const execute = runInNewContext(`async function execute(provider, op, params) { ${dispatch} }\nexecute`, {
  listZaiChats: async () => ({ chats: [{ id: 'synthetic-zai' }] }),
  chatGptAccount: async () => { throw new Error('retired_operation_reached'); },
});

test('the Herder extension transport advertises only Z.ai', () => {
  assert.deepEqual(Object.keys(providers), ['zai']);
});
test('ChatGPT extension dispatch refuses before touching any page', async () => {
  await assert.rejects(() => execute('chatgpt', 'account', {}), /unsupported_page_operation/);
});
test('Z.ai extension dispatch preserves its list', async () => {
  assert.equal(JSON.stringify(await execute('zai', 'list', { limit: 1 })), '{"chats":[{"id":"synthetic-zai"}]}');
});
