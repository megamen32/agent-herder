import assert from 'node:assert/strict';
import {webcrypto} from 'node:crypto';
import {readFile} from 'node:fs/promises';
import vm from 'node:vm';

const source = await readFile(new URL('account.js', import.meta.url), 'utf8');
const chatGptAccount = vm.runInNewContext(`(${source})`, {
  URL,
  TextEncoder,
  crypto: webcrypto,
  location: {origin: 'https://chatgpt.com', href: 'https://chatgpt.com/'},
  fetch: async url => {
    assert.equal(url, 'https://chatgpt.com/api/auth/session');
    return {ok: true, json: async () => ({account: {id: 'fixture'}, user: {id: 'user'}})};
  },
});

const observed = await chatGptAccount();
assert.equal(observed.origin, 'https://chatgpt.com');
assert.equal(observed.scope, await digest('fixture'));
assert.equal(observed.userioScope, await digest(JSON.stringify({provider: 'chatgpt', user_id: 'user', account_id: 'fixture'})));

async function digest(value) {
  const bytes = await webcrypto.subtle.digest('SHA-256', new TextEncoder().encode(value));
  return [...new Uint8Array(bytes)].map(byte => byte.toString(16).padStart(2, '0')).join('');
}
