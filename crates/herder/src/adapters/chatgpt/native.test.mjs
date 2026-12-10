// node --test native.test.mjs (PLAYWRIGHT_MODULE may name playwright-core/index.mjs).
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {readFile} from 'node:fs/promises';
import {after, before, test} from 'node:test';

const {chromium} = await import(process.env.PLAYWRIGHT_MODULE || 'playwright-core');
const [native, composer, read, cancel, download, network] = await Promise.all(
  ['native.js', 'composer.js', 'read.js', 'cancel.js', 'download.js', 'network.js'].map(file => readFile(new URL(file, import.meta.url), 'utf8'))
);
const origin = 'https://chatgpt.com';
const scope = createHash('sha256').update('fixture').digest('hex');
const text = 'same prompt';
let browser;
before(async () => {
  browser = await chromium.launch({channel: 'chrome', args: [
    '--proxy-server=http://127.0.0.1:9', '--proxy-bypass-list=<-loopback>',
    '--host-resolver-rules=MAP * ~NOTFOUND', '--disable-quic',
  ]});
});
after(() => browser?.close());

async function fixture(t, id = null) {
  const context = await browser.newContext({serviceWorkers: 'block'});
  t.after(() => context.close());
  const page = await context.newPage();
  const url = origin + (id ? '/c/' + id : '/');
  await context.route('**/*', route => route.request().url() === url
    ? route.fulfill({contentType: 'text/html', body: '<button type="button" data-testid="mode-selector">Chat</button>' +
        '<form><textarea id="prompt-textarea"></textarea>' +
        '<input type="file" hidden><button type="submit" data-testid="send-button">Send</button></form>'})
    : route.abort('blockedbyclient'));
  await page.goto(url);
  await page.evaluate(() => {
    window.account = 'fixture';
    window.chats = {old: {conversation_id: 'old', messages: [
      {id: 'old-user', author: {role: 'user'}, content: {parts: ['same prompt']}, create_time: 1},
    ]}};
    window.inventory = [{id: 'old', create_time: 1, update_time: 1}];
    window.fetch = async path => {
      const url = new URL(path, location.origin);
      if (url.pathname === '/api/auth/session') return Response.json({account: {id: account}, accessToken: 'fixture'});
      if (url.pathname === '/backend-api/conversations') return Response.json({items: inventory, total: inventory.length});
      const row = chats[url.pathname.split('/').pop()];
      if (!row) throw Error('unexpected fixture read');
      return Response.json(row);
    };
    window.inputs = window.clicks = 0;
    document.addEventListener('input', e => { if (e.target.matches('textarea')) inputs++; });
    document.querySelector('form').onsubmit = e => { e.preventDefault(); clicks++; };
  });
  const operations = {activity: read, read, recovery: read, cancel, download};
  const call = (op, args = {}) => page.evaluate(
    '(' + native + ')(' + (operations[op] || composer) + ',' +
    JSON.stringify({op, id, text, scope, maxBytes: 2 * 1024 * 1024, ...args}) + ',(' + network + '))'
  );
  return {page, call};
}

test('pending attachments preserve an empty draft and block navigation, input and click', async t => {
  const {page, call} = await fixture(t);
  const file = page.locator('input[type=file]');
  await file.setInputFiles({name: 'draft.txt', mimeType: 'text/plain', buffer: Buffer.from('draft')});
  assert.equal((await call('open', {id: 'old'})).error, 'preflight');
  assert.equal((await call('baseline')).error, 'preflight');
  assert.equal((await call('fill')).value, false);
  assert.equal(page.url(), origin + '/');
  assert.deepEqual(await page.evaluate(() => [
    inputs, clicks, document.querySelector('textarea').value, document.querySelector('input').files[0].name, account,
  ]), [0, 0, '', 'draft.txt', 'fixture']);

  await file.setInputFiles([]);
  assert.deepEqual((await call('baseline')).value, []);
  assert.equal((await call('fill')).value, true);
  // Uploaded previews can survive after the file picker has been reset.
  await page.locator('form').evaluate(form => form.insertAdjacentHTML('beforeend',
    '<button type="button" aria-label="Remove file">draft.txt</button>'));
  assert.equal((await call('click')).value, false);
  assert.deepEqual(await page.evaluate(() => [clicks, document.querySelector('textarea').value]), [0, text]);
});

test('a leftover home text draft does not block opening a chat in a Herder tab', async t => {
  const {page, call} = await fixture(t);
  await page.locator('textarea').fill('text a failed send left behind');
  // The fixture blocks the navigation itself; the call must get past preflight.
  const opened = await call('open', {id: 'old'}).catch(() => ({navigated: true}));
  assert.notEqual(opened.error, 'preflight');
  assert.ok(opened.value === true || opened.navigated);
});

test('ambiguous send controls and a changed account preserve the draft', async t => {
  const {page, call} = await fixture(t, 'old');
  const duplicate = () => page.locator('form').evaluate(form => form.append(form.querySelector('button').cloneNode(true)));
  await duplicate();
  assert.equal((await call('baseline')).error, 'preflight');
  assert.equal((await call('fill')).value, false);
  assert.equal(await page.evaluate(() => inputs), 0);
  await page.locator('button').last().evaluate(button => button.remove());
  assert.deepEqual((await call('baseline')).value, ['old-user']);
  assert.equal((await call('fill')).value, true);
  await duplicate();
  assert.equal((await call('click')).value, false);
  await page.locator('button').last().evaluate(button => button.remove());
  await page.evaluate(() => { account = 'other'; });
  assert.equal((await call('click')).error, 'account');
  assert.deepEqual(await page.evaluate(() => [clicks, document.querySelector('textarea').value]), [0, text]);
});

test('first receipt rejects a scripted same-document navigation to an old exact duplicate', async t => {
  const {page, call} = await fixture(t);
  const before = (await call('baseline')).value;
  assert.equal((await call('fill')).value, true);
  await page.evaluate(() => { document.querySelector('form').addEventListener('submit',
    () => history.replaceState({}, '', '/c/old')); });
  assert.equal((await call('click')).value, true);
  const receipt = await call('receipt', {before});
  assert.equal(receipt.error, 'preflight');
  assert.equal(await page.evaluate(() => clicks), 1);
});

test('new chats pin regular Chat mode before the first send', async t => {
  const {page, call} = await fixture(t);
  await page.evaluate(() => {
    const mode = document.querySelector('[data-testid="mode-selector"]');
    mode.textContent = 'Work';
    mode.onclick = () => {
      const chat = document.createElement('button');
      chat.textContent = 'Chat';
      chat.onclick = () => { mode.textContent = 'Chat'; chat.remove(); };
      document.body.append(chat);
    };
  });
  assert.deepEqual((await call('baseline')).value, []);
  assert.equal(await page.locator('[data-testid="mode-selector"]').innerText(), 'Chat');
});

test('new chats wait for a delayed mode control before the first send', async t => {
  const {page, call} = await fixture(t);
  await page.evaluate(() => {
    document.querySelector('[data-testid="mode-selector"]').remove();
    setTimeout(() => {
      const mode = document.createElement('button');
      mode.dataset.testid = 'mode-selector';
      mode.textContent = 'Chat';
      document.body.prepend(mode);
    }, 50);
  });
  assert.deepEqual((await call('baseline')).value, []);
});

test('bezbrowser submit clicks the provider control after CDP input', async t => {
  const {page, call} = await fixture(t);
  const ticket = 'attempt-cdp-click';
  assert.deepEqual((await call('baseline', {ticket})).value, []);
  assert.equal((await call('fill', {ticket, text})).value, true);
  assert.equal((await call('click', {ticket, cdpClick: true})).value, true);
  assert.equal(await page.evaluate(() => clicks), 1);
});

test('a mode change after baseline refuses the send before click', async t => {
  const {page, call} = await fixture(t, 'old');
  assert.deepEqual((await call('baseline')).value, ['old-user']);
  assert.equal((await call('fill')).value, true);
  await page.locator('[data-testid="mode-selector"]').evaluate(mode => { mode.textContent = 'Work'; });
  assert.equal((await call('click')).value, false);
  assert.equal(await page.evaluate(() => clicks), 0);
});

test('a newly published conversation confirms its own native user ID', async t => {
  const {page, call} = await fixture(t);
  const before = (await call('baseline')).value;
  assert.equal((await call('fill')).value, true);
  await page.evaluate(() => {
    document.querySelector('form').addEventListener('submit', () => {
      chats.fresh = {conversation_id: 'fresh', messages: [
        {id: 'new-user', author: {role: 'user'}, content: {parts: ['same prompt']}, create_time: 2},
      ]};
      inventory.push({id: 'fresh', create_time: 2, update_time: 2});
      history.replaceState({}, '', '/c/fresh');
    });
  });
  assert.equal((await call('click')).value, true);
  assert.deepEqual((await call('receipt', {before})).value, {id: 'fresh', messageId: 'new-user'});
  assert.equal(await page.evaluate(() => clicks), 1);
});

test('a visible new route confirms the first receipt after the navigation witness is lost', async t => {
  const {page, call} = await fixture(t);
  const ticket = 'attempt-route-readback';
  const before = (await call('baseline', {ticket})).value;
  assert.deepEqual(before, []);
  assert.equal((await call('fill', {ticket, text})).value, true);
  assert.equal((await call('click', {ticket, cdpClick: true})).value, true);
  assert.deepEqual((await call('receipt', {before, ticket})).value, {id: null, messageId: null});
  await page.evaluate(() => {
    chats.fresh = {conversation_id: 'fresh', messages: [
      {id: 'new-user', author: {role: 'user'}, content: {parts: ['same prompt']}},
    ]};
    inventory.push({id: 'fresh', create_time: 2, update_time: 2});
    history.replaceState({}, '', '/c/fresh');
    globalThis[Symbol.for('agent-herder.chatgpt.submission')].route = null;
  });
  assert.deepEqual((await call('receipt', {before, ticket})).value,
    {id: 'fresh', messageId: 'new-user'});
});

test('the optimistic local route after Send neither interrupts nor fails the first receipt', async t => {
  const {page, call} = await fixture(t);
  const ticket = 'attempt-local-route';
  const before = (await call('baseline', {ticket})).value;
  assert.equal((await call('fill', {ticket, text})).value, true);
  await page.evaluate(() => {
    document.querySelector('form').addEventListener('submit', () =>
      history.replaceState({}, '', '/c/local-chatgpt%3Aee3dcb56-e8f5-425a-9c1a-4a048e2e2996'));
  });
  assert.equal((await call('click', {ticket})).value, true);
  assert.equal((await call('witness', {ticket})).value, null);
  assert.deepEqual((await call('receipt', {before, ticket})).value, {id: null, messageId: null});
  await page.evaluate(() => {
    chats.fresh = {conversation_id: 'fresh', messages: [
      {id: 'new-user', author: {role: 'user'}, content: {parts: ['same prompt']}, create_time: 2},
    ]};
    inventory.push({id: 'fresh', create_time: 2, update_time: 2});
    history.replaceState({}, '', '/c/fresh');
  });
  assert.deepEqual((await call('witness', {ticket})).value, {route: 'fresh'});
  assert.deepEqual((await call('receipt', {before, ticket})).value, {id: 'fresh', messageId: 'new-user'});
  assert.equal(await page.evaluate(() => clicks), 1);
});

test('clearing the shared home draft removes only the text Herder sent', async t => {
  const {page, call} = await fixture(t);
  await page.evaluate(() => { document.querySelector('textarea').value = 'a person typed this'; });
  assert.equal((await call('clearDraft')).value, false);
  assert.equal(await page.evaluate(() => document.querySelector('textarea').value), 'a person typed this');
  await page.evaluate(() => { document.querySelector('textarea').value = '  same prompt\n'; });
  assert.equal((await call('clearDraft')).value, false);
  assert.equal(await page.evaluate(() => document.querySelector('textarea').value), '  same prompt\n');
  await page.evaluate(() => { document.querySelector('textarea').value = 'same prompt'; });
  assert.equal((await call('clearDraft')).value, true);
  assert.equal(await page.evaluate(() => document.querySelector('textarea').value), '');
  assert.equal(await page.evaluate(() => clicks), 0);
});

test('a user opening a new chat between two receipts cannot claim the send', async t => {
  const {page, call} = await fixture(t);
  const before = (await call('baseline')).value;
  assert.equal((await call('fill')).value, true);
  assert.equal((await call('click')).value, true);
  assert.deepEqual((await call('receipt', {before})).value, {id: null, messageId: null});
  await page.evaluate(() => {
    chats.unrelated = {conversation_id: 'unrelated', messages: [
      {id: 'duplicate', author: {role: 'user'}, content: {parts: ['same prompt']}},
    ]};
    inventory.push({id: 'unrelated'});
    const link = document.createElement('a');
    link.href = '/c/unrelated';
    link.textContent = 'Other conversation';
    link.onclick = event => {
      event.preventDefault();
      history.pushState({}, '', link.href);
    };
    document.body.append(link);
  });
  await page.getByText('Other conversation').click();
  assert.equal((await call('witness')).value, null);
  assert.equal((await call('receipt', {before})).error, 'preflight');
  assert.equal(await page.evaluate(() => clicks), 1);
});

test('the labeled Chat composer is ready only after the pending home textarea hydrates', async t => {
  const {page, call} = await fixture(t);
  await page.evaluate(() => {
    const form = document.querySelector('form');
    const pending = document.createElement('textarea');
    pending.id = 'pending-home-input';
    pending.setAttribute('aria-label', 'Ask ChatGPT');
    form.replaceWith(pending);
    form.querySelector('textarea').outerHTML =
      '<div contenteditable="true" role="textbox" aria-label="Ask ChatGPT"><p><br></p></div>';
    form.querySelector('button').outerHTML = '<button aria-label="Send"></button>';
    setTimeout(() => pending.replaceWith(form), 50);
  });
  assert.deepEqual((await call('baseline')).value, []);
  assert.equal((await call('fill')).value, true);
  assert.equal((await call('click')).value, true);
  assert.equal(await page.evaluate(() => clicks), 1);
});

test('hydrated Carevio mode switch identifies regular Chat before the provider click', async t => {
  const {page, call} = await fixture(t);
  await page.evaluate(() => {
    document.querySelector('textarea').outerHTML =
      '<div class="ProseMirror" role="textbox" contenteditable="true" aria-label="Ask ChatGPT" data-composer-markdown><p><br></p></div>';
    document.querySelector('form button').outerHTML = '<button type="submit" aria-label="Send"></button>';
  });
  assert.deepEqual((await call('baseline')).value, []);
  assert.equal((await call('fill')).value, true);
  await page.evaluate(() => {
    document.querySelector('[data-testid="mode-selector"]').outerHTML =
      '<button aria-label="Switch mode, current mode: ChatGPT"></button><button aria-pressed="true">Chat</button><button aria-pressed="false">Work</button>' +
      '<button aria-label="Select ChatGPT model"></button>';
  });
  assert.equal((await call('click')).value, true);
  assert.equal(await page.evaluate(() => clicks), 1);
});

test('a conversation keeps the explicit ChatGPT mode label without the home toggles', async t => {
  const {page, call} = await fixture(t, 'old');
  await page.evaluate(() => {
    document.querySelector('[data-testid="mode-selector"]').outerHTML =
      '<button aria-haspopup="menu" aria-label="Switch mode, current mode: ChatGPT"></button>';
  });
  assert.deepEqual((await call('baseline')).value, ['old-user']);
  assert.equal((await call('fill')).value, true);
  await page.locator('[aria-haspopup="menu"]').evaluate(el => el.setAttribute('aria-label', 'Switch mode, current mode: Work'));
  assert.equal((await call('click')).value, false);
  assert.equal(await page.evaluate(() => clicks), 0);
});

test('a Russian UI mode switch names regular Chat inside a conversation', async t => {
  const {page, call} = await fixture(t, 'old');
  await page.evaluate(() => {
    document.querySelector('[data-testid="mode-selector"]').outerHTML =
      '<button aria-haspopup="menu" aria-label="Переключить режим, текущий режим: ChatGPT">ChatGPT</button>' +
      '<button aria-label="Выбрать модель ChatGPT">6 Pro</button>';
  });
  assert.deepEqual((await call('baseline')).value, ['old-user']);
  assert.equal((await call('fill')).value, true);
  assert.equal((await call('click')).value, true);
  assert.equal(await page.evaluate(() => clicks), 1);
});

test('a first-send witness is bound to the same attempt ticket', async t => {
  const {page, call} = await fixture(t);
  const args = {ticket: 'attempt-1'};
  assert.deepEqual((await call('baseline', args)).value, []);
  assert.equal((await call('fill', {...args, text})).value, true);
  await page.evaluate(() => {
    document.querySelector('form').addEventListener('submit', () => {
      chats.fresh = {conversation_id: 'fresh', messages: [
        {id: 'new-user', author: {role: 'user'}, content: {parts: ['same prompt']}},
      ]};
      inventory.push({id: 'fresh', create_time: 2, update_time: 2});
      history.replaceState({}, '', '/c/fresh');
    });
  });
  assert.equal((await call('click', args)).value, true);
  assert.equal((await call('witness', {ticket: 'other-attempt'})).value, null);
  assert.deepEqual((await call('witness', args)).value, {route: 'fresh'});
});

test('the exact loaded chat surface overrides stale native async status', async t => {
  const {page, call} = await fixture(t, 'old');
  for (const [status, expected] of [[-1, 'idle'], [3, 'idle'], [4, 'idle'], ['running', 'idle'], [0, 'idle']]) {
    await page.evaluate(status => { inventory[0].async_status = chats.old.async_status = status; }, status);
    assert.equal((await call('activity')).value.activity, expected);
  }
  await page.evaluate(() => { history.replaceState({}, '', '/c/other'); });
  for (const [status, expected] of [[-1, 'busy'], [4, 'unknown'], [0, 'idle'], ['unrecognized', 'unknown']]) {
    await page.evaluate(status => { inventory[0].async_status = chats.old.async_status = status; }, status);
    assert.equal((await call('activity')).value.activity, expected);
  }
});

test('read preserves observed message metadata including end_turn false', async t => {
  const {page, call} = await fixture(t, 'old');
  await page.evaluate(() => {
    chats.old.messages.push({id: 'a1', author: {role: 'assistant'}, channel: 'commentary',
      status: 'in_progress', end_turn: false, content: {parts: ['Working']}});
  });
  const [user, assistant] = (await call('read')).value.messages;
  assert.deepEqual([assistant.phase, assistant.completionStatus, assistant.endTurn], ['commentary', 'in_progress', false]);
  assert.ok(!Object.hasOwn(user, 'phase') && !Object.hasOwn(user, 'completionStatus') && !Object.hasOwn(user, 'endTurn'));
});

test('recovery requires explicit failure at the current branch head and its exact user parent', async t => {
  const {page, call} = await fixture(t, 'old');
  await page.evaluate(() => {
    chats.old.messages.push({id: 'failed', parent_id: 'old-user', author: {role: 'assistant'},
      status: 'failed', end_turn: false, create_time: 1, content: {parts: ['provider failure']}});
  });
  assert.deepEqual((await call('recovery')).value, {
    id: 'old', turnId: 'failed', inputItemId: 'old-user', status: 'failed', startedAtMs: 1000,
  });
  await page.evaluate(() => {
    chats.old.messages.push({id: 'new-user', author: {role: 'user'}, content: {parts: ['new input']}});
  });
  assert.equal((await call('recovery')).value, null);
  await page.evaluate(() => {
    chats.old.messages.push({id: 'complete', parent_id: 'new-user', author: {role: 'assistant'},
      status: 'finished_successfully', end_turn: true, content: {parts: ['done']}});
  });
  assert.equal((await call('recovery')).value, null);
});

test('recovery rechecks the failed input immediately before clicking', async t => {
  for (const stale of [false, true]) {
    const {page, call} = await fixture(t, 'old');
    await page.evaluate(() => {
      chats.old.messages.push({id: 'failed', parent_id: 'old-user', author: {role: 'assistant'},
        status: 'failed', create_time: 2, content: {parts: ['provider failure']}});
    });
    const recovery = {turnId: 'failed', inputItemId: 'old-user'};
    assert.deepEqual((await call('baseline', {recovery})).value, ['old-user']);
    assert.equal((await call('fill', {recovery})).value, true);
    if (stale) await page.evaluate(() => {
      chats.old.messages.push({id: 'later', author: {role: 'user'}, content: {parts: ['new input']}});
    });
    assert.equal((await call('click', {recovery})).value, !stale);
    assert.equal(await page.evaluate(() => clicks), stale ? 0 : 1);
    if (stale) assert.equal(await page.locator('textarea').inputValue(), '');
  }
});

test('attachment-only submit waits for the composer upload and proves the new native user ID and files', async t => {
  const {page, call} = await fixture(t, 'old');
  await page.evaluate(() => {
    const form = document.querySelector('form');
    const picker = form.querySelector('input');
    const send = form.querySelector('button');
    picker.multiple = true;
    picker.onchange = async () => {
      send.disabled = true;
      const files = [...picker.files];
      picker.value = '';
      window.uploads = [];
      for (const [i, file] of files.entries()) {
        const id = 'file-' + i;
        uploads.push({id, name: file.name, mimeType: file.type, size: file.size,
          bytes: [...new Uint8Array(await file.arrayBuffer())]});
        const chip = document.createElement('span');
        chip.dataset.fileId = id;
        chip.textContent = file.name;
        form.append(chip);
      }
      send.disabled = false;
    };
    form.addEventListener('submit', () => {
      chats.old.messages.push({id: 'new-user', author: {role: 'user'}, metadata: {attachments: uploads},
        content: {parts: [{content_type: 'image_asset_pointer', asset_pointer: 'file-service://file-0'}, '']}});
    });
  });
  const args = {text: '', ticket: 'upload-1'};
  const before = (await call('baseline', args)).value;
  const attachments = [{name: 'photo.webp', mime_type: 'image/webp', data_base64: 'AP8B'},
    {name: 'данные.bin', mime_type: 'application/octet-stream', data_base64: 'MAo='}];
  assert.equal((await call('fill', {...args, attachments})).value, true);
  assert.equal((await call('click', {...args, ticket: 'different-reader'})).value, false);
  assert.equal((await call('click', args)).value, true);
  assert.deepEqual((await call('receipt', {...args, before})).value, {id: 'old', messageId: 'new-user'});
  const attached = (await call('read')).value.messages.at(-1).attachments;
  assert.deepEqual(attached, [{id: 'file-0', name: 'photo.webp', mime_type: 'image/webp', image: true},
    {id: 'file-1', name: 'данные.bin', mime_type: 'application/octet-stream'}]);
  assert.equal((await call('click', args)).value, false);
  assert.deepEqual(await page.evaluate(() => [inputs, clicks, uploads.map(f => f.bytes)]), [0, 1, [[0, 255, 1], [48, 10]]]);
  await page.evaluate(() => { chats.old.messages.at(-1).metadata.attachments.pop(); });
  assert.equal((await call('receipt', {...args, before})).error, 'preflight');
});

test('attachment fill waits for the hydrated file picker to become enabled', async t => {
  const {page, call} = await fixture(t, 'old');
  await page.locator('input').evaluate(input => {
    input.disabled = true;
    setTimeout(() => { input.disabled = false; }, 100);
  });
  await call('baseline');
  assert.equal((await call('fill', {
    attachments: [{name: 'note.txt', mime_type: 'text/plain', data_base64: 'aGVsbG8K'}]
  })).value, true);
});

test('bezbrowser can select a hydrated picker before its inline upload', async t => {
  const {page, call} = await fixture(t, 'old');
  const args = {ticket: 'remote-upload'};
  await call('baseline', args);
  const attachments = [{name: 'note.txt', mime_type: 'text/plain'}];
  const selector = (await call('picker', {...args, attachments})).value;
  await page.locator(selector).setInputFiles({
    name: 'note.txt', mimeType: 'text/plain', buffer: Buffer.from('hello')
  });
  assert.equal((await call('fill', args)).value, true);
});

test('a second file selection with the same name invalidates an otherwise ready send', async t => {
  const {page, call} = await fixture(t, 'old');
  await call('baseline');
  assert.equal((await call('fill', {attachments: [{name: 'x.bin', mime_type: 'application/octet-stream', data_base64: 'AQ=='}]})).value, true);
  await page.locator('input').setInputFiles({name: 'x.bin', mimeType: 'application/octet-stream', buffer: Buffer.from([2])});
  assert.equal((await call('click')).value, false);
  assert.equal((await call('baseline')).error, 'preflight');
  assert.equal(await page.evaluate(() => clicks), 0);
});

test('a cleared picker still uploading reserves the composer, and a manual submit cannot be repeated', async t => {
  const {page, call} = await fixture(t, 'old');
  await page.locator('input').evaluate(input => {
    input.onchange = () => { input.value = ''; document.querySelector('button').disabled = true; window.uploading = true; };
  });
  const args = {ticket: 'first', text: ''};
  await call('baseline', args);
  const filling = call('fill', {...args, attachments: [{name: 'x.txt', mime_type: 'text/plain', data_base64: 'eA=='}]});
  await page.waitForFunction(() => window.uploading);
  assert.equal((await call('baseline', {ticket: 'second'})).error, 'preflight');
  await page.locator('form').evaluate(form => {
    form.insertAdjacentHTML('beforeend', '<span class="group/composer-attachment"><span>x.txt</span></span>');
    form.querySelector('button').disabled = false;
  });
  assert.equal((await filling).value, true);
  await page.locator('form').evaluate(form => form.requestSubmit());
  assert.equal((await call('click', args)).value, 'unknown');
  assert.equal(await page.evaluate(() => clicks), 1);
});

async function originalFixture(t) {
  const ctx = await fixture(t, 'old');
  await ctx.page.evaluate(() => {
    const pointer = (id, metadata = {}) => ({content_type: 'image_asset_pointer',
      asset_pointer: 'sediment://' + id, metadata});
    chats.other = {conversation_id: 'other', messages: [
      {id: 'u', author: {role: 'user'}, content: {parts: [pointer('file_user')]}},
      {id: 'a', author: {role: 'assistant'}, channel: 'final',
        content: {parts: [pointer('file_assistant', {filename: 'image.webp', mime_type: 'image/webp'})]}},
      {id: 'bin', author: {role: 'user'}, metadata: {attachments: [{id: 'file_bin', name: 'data.bin', mimeType: 'application/octet-stream'}]}},
      {id: 'links', author: {role: 'assistant'}, content: {parts: ['[report](sandbox:/mnt/data/report.pdf) https://evil.invalid/image.jpg']}},
      {id: 'private', author: {role: 'assistant'}, channel: 'analysis', content: {parts: [pointer('file_hidden')]}},
    ]};
    window.signedUrl = 'https://region-1.media.oaiusercontent.com/opaque/7d09/photo?sig=fixture';
    window.requests = [];
    window.lengths = [3, 2];
    const provider = window.fetch;
    window.fetch = async (path, options = {}) => {
      const url = new URL(path, location.origin);
      if (url.pathname.endsWith('/download')) {
        requests.push({descriptor: url.pathname, chat: url.searchParams.get('conversation_id'),
          authenticated: Boolean(options.headers.authorization && options.headers['chatgpt-account-id'])});
        return Response.json({download_url: signedUrl});
      }
      if (url.href === signedUrl && options.referrerPolicy === 'no-referrer') {
        requests.push({original: url.href, credentials: options.credentials, redirect: options.redirect,
          referrer: options.referrerPolicy, headers: options.headers || {}});
        let i = 0;
        return new Response(new ReadableStream({pull(controller) {
          if (i === lengths.length) {
            if (window.switchAccount) account = 'switched';
            controller.close();
          } else controller.enqueue(new Uint8Array(lengths[i++]).fill(i));
        }}), {headers: {'content-type': 'image/jpeg'}});
      }
      return provider(path, options);
    };
  });
  const file = (messageId, attachmentId, args = {}) => ctx.call('download', {id: 'other', messageId, attachmentId, ...args});
  return {...ctx, file};
}

test('user and assistant pointer-only images resolve scoped CDN originals with honest MIME and filename', async t => {
  const {page, call, file} = await originalFixture(t);
  const {messages} = (await call('read', {id: 'other'})).value;
  assert.deepEqual(messages.map(m => [m.id, m.attachments]), [
    ['u', [{id: 'file_user', name: 'file_user', mime_type: 'application/octet-stream', image: true}]],
    ['a', [{id: 'file_assistant', name: 'image.webp', mime_type: 'image/webp', image: true}]],
    ['bin', [{id: 'file_bin', name: 'data.bin', mime_type: 'application/octet-stream'}]], ['links', []],
  ]);
  assert.equal(messages[2].text, '');
  for (const [mid, aid, name, mime] of [['u', 'file_user', 'file_user', 'image/jpeg'],
    ['a', 'file_assistant', 'image.webp', 'image/webp']]) {
    assert.deepEqual((await file(mid, aid)).value, {id: 'other', messageId: mid, attachmentId: aid,
      attachment: {name, mime_type: mime, data_base64: 'AQEBAgI='}});
  }
  assert.equal(page.url(), origin + '/c/old');
  const calls = await page.evaluate(() => requests);
  assert.deepEqual(calls[0], {descriptor: '/backend-api/files/file_user/download', chat: 'other', authenticated: true});
  assert.deepEqual(calls[1], {original: 'https://region-1.media.oaiusercontent.com/opaque/7d09/photo?sig=fixture',
    credentials: 'omit', redirect: 'error', referrer: 'no-referrer', headers: {}});
  for (const [mid, aid] of [['u', 'file_assistant'], ['links', 'report'], ['private', 'file_hidden']]) {
    assert.equal((await file(mid, aid)).error, 'missing');
  }
  assert.equal(await page.evaluate(() => requests.length), calls.length);
});

test('download rejects untrusted descriptors, oversize streams and account changes before returning bytes', async t => {
  const {page, file} = await originalFixture(t);
  for (const url of ['https://oaiusercontent.com.example.org/x', 'http://cdn.oaiusercontent.com/x',
    'https://cdn.oaiusercontent.com:444/x', 'https://user@cdn.oaiusercontent.com/x',
    origin + '/backend-api/estuary/content?id=file_other', origin + '/api/auth/session',
    origin + '/backend-api/estuary/content?id=file_user&id=other']) {
    await page.evaluate(url => { signedUrl = url; }, url);
    assert.equal((await file('u', 'file_user')).error, 'invalid');
  }
  assert.equal(await page.evaluate(() => requests.some(r => r.original)), false);
  await page.evaluate(() => { signedUrl = location.origin + '/backend-api/estuary/content?id=file_user'; });
  assert.equal((await file('u', 'file_user', {maxBytes: 4})).error, 'too_large');
  assert.equal((await file('u', 'file_user', {maxBytes: 5})).value.attachment.data_base64, 'AQEBAgI=');
  await page.evaluate(() => { window.switchAccount = true; });
  assert.equal((await file('u', 'file_user')).error, 'account');
});

test('old references use only the full selected ancestry; recent and cross-file reads stay on the fast path', async t => {
  const {page, file} = await originalFixture(t);
  await page.evaluate(() => {
    const message = id => ({id, author: {role: 'assistant'},
      metadata: {attachments: [{id: 'file-' + id, name: id + '.pdf', mimeType: 'application/pdf'}]}});
    const mapping = {root: {parent: null, message: message('archived')},
      sibling: {parent: 'root', message: message('off-branch')}};
    let parent = 'root';
    for (let i = 0; i < 1100; ++i) {
      const key = 'recent-' + i;
      mapping[key] = {parent, message: {id: key, author: {role: 'user'}, content: {parts: ['later']}}};
      parent = key;
    }
    window.full = {conversation_id: 'other', current_node: parent, mapping};
    window.fullReads = 0;
    const provider = window.fetch;
    window.fetch = (path, options) => {
      if (new URL(path, location.origin).pathname === '/backend-api/conversation/other') {
        fullReads++;
        return Response.json(full);
      }
      return provider(path, options);
    };
  });
  assert.equal((await file('u', 'file_user')).value.attachment.data_base64, 'AQEBAgI=');
  assert.equal((await file('u', 'file-archived')).error, 'missing');
  assert.equal(await page.evaluate(() => fullReads), 0);
  assert.deepEqual((await file('archived', 'file-archived')).value.attachment,
    {name: 'archived.pdf', mime_type: 'application/pdf', data_base64: 'AQEBAgI='});
  const acquired = await page.evaluate(() => requests.length);
  assert.equal((await file('off-branch', 'file-off-branch')).error, 'missing');
  assert.equal((await file('unknown', 'file-archived')).error, 'missing');
  assert.equal((await file('archived', 'file-off-branch')).error, 'missing');
  await page.evaluate(() => { full.current_node = null; });
  assert.equal((await file('archived', 'file-archived')).error, 'mapping');
  await page.evaluate(() => { full.conversation_id = 'wrong'; });
  assert.equal((await file('archived', 'file-archived')).error, 'identity');
  assert.equal(await page.evaluate(() => requests.length), acquired);
});

async function stopFixture(t) {
  const ctx = await fixture(t, 'old');
  await ctx.page.evaluate(() => {
    document.body.insertAdjacentHTML('afterbegin',
      '<article data-chatgpt-search-message-ids=\'["old-user"]\'><div data-user-message-bubble>prompt</div></article>');
    document.querySelector('form').insertAdjacentHTML('beforeend', '<button type="button" data-testid="stop-button">Stop</button>');
    const stop = document.querySelector('[data-testid="stop-button"]');
    chats.old.is_generating = true;
    chats.old.messages.push({id: 'a1', author: {role: 'assistant'}, status: 'in_progress', end_turn: false});
    window.stops = 0;
    stop.onclick = () => {
      stops++;
      if (window.ignoreStop) return;
      chats.old.is_generating = false;
      chats.old.messages.at(-1).status = 'finished_successfully';
      stop.hidden = true;
    };
  });
  return {...ctx, cancel: (inputMessageId, args = {}) => ctx.call('cancel', {inputMessageId, ...args})};
}

test('Stop confirms the selected native input, returns false for an idle or unrelated turn', async t => {
  const {page, cancel} = await stopFixture(t);
  assert.equal((await cancel('another-input')).value.stopped, false);
  assert.equal((await cancel('old-user', {id: 'another-chat'})).value.stopped, false);
  await page.locator('[data-user-message-bubble]').evaluate(el => { el.dataset.messageId = 'conflicting-input'; });
  assert.equal((await cancel('old-user')).error, 'unconfirmed');
  await page.locator('[data-user-message-bubble]').evaluate(el => { delete el.dataset.messageId; });
  await page.locator('[data-testid="stop-button"]').evaluate(el => el.after(el.cloneNode(true)));
  assert.equal((await cancel('old-user')).error, 'unconfirmed');
  await page.locator('[data-testid="stop-button"]').last().evaluate(el => el.remove());
  assert.deepEqual((await cancel('old-user')).value, {id: 'old', inputMessageId: 'old-user', stopped: true});
  assert.equal((await cancel('old-user')).value.stopped, false);
  assert.equal(await page.evaluate(() => stops), 1);
});

test('an unconfirmed Stop or account change cannot replay the click', async t => {
  const {page, cancel} = await stopFixture(t);
  await page.evaluate(() => { window.ignoreStop = true; });
  assert.equal((await cancel('old-user')).error, 'unconfirmed');
  assert.equal((await cancel('old-user')).error, 'unconfirmed');
  await page.evaluate(() => { account = 'switched'; });
  assert.equal((await cancel('old-user')).error, 'account');
  assert.equal(await page.evaluate(() => stops), 1);
});


test('first-send refusals identify the stage without exposing draft content', async t => {
  const {page, call} = await fixture(t);
  await page.locator('textarea').fill('private user draft');
  const blocked = await call('baseline', {ticket: 'reason-draft'});
  assert.equal(blocked.error, 'preflight');
  assert.equal(blocked.reason, 'chatgpt_baseline_draft_not_empty');
  assert.ok(!JSON.stringify(blocked).includes('private user draft'));
  assert.equal(await page.evaluate(() => clicks), 0);

  await page.locator('textarea').fill('');
  const picker = page.locator('input[type=file]');
  await picker.setInputFiles({name: 'private-file.txt', mimeType: 'text/plain', buffer: Buffer.from('private bytes')});
  const open = await call('open', {id: 'old'});
  assert.equal(open.error, 'preflight');
  assert.equal(open.reason, 'chatgpt_open_attachments_pending');
  assert.ok(!JSON.stringify(open).includes('private-file.txt'));
  assert.equal(page.url(), origin + '/');
});

test('fill and click refusals retain false and a finite stage reason', async t => {
  const {page, call} = await fixture(t);
  const ticket = 'reason-fill-click';
  const unprepared = await call('fill', {ticket});
  assert.equal(unprepared.value, false);
  assert.equal(unprepared.reason, 'chatgpt_fill_not_prepared');
  assert.deepEqual((await call('baseline', {ticket})).value, []);
  assert.equal((await call('fill', {ticket})).value, true);
  await page.locator('[data-testid="mode-selector"]').evaluate(el => { el.textContent = 'Work'; });
  const click = await call('click', {ticket});
  assert.equal(click.value, false);
  assert.equal(click.reason, 'chatgpt_click_mode_changed');
  assert.equal(await page.evaluate(() => clicks), 0);
});


test('baseline rate limiting sends nothing and never arms a witness or retries inventory', async t => {
  const {page, call} = await fixture(t);
  await page.evaluate(() => {
    const original = window.fetch;
    window.inventoryReads = 0;
    window.fetch = async path => {
      if (new URL(path, location.origin).pathname === '/backend-api/conversations') {
        inventoryReads++;
        return new Response(null, {status: 429});
      }
      return original(path);
    };
  });
  const result = await call('baseline', {ticket: 'rate-limited-first-send'});
  assert.equal(result.error, 'provider');
  assert.equal(result.status, 429);
  assert.deepEqual(await page.evaluate(() => ({
    inventoryReads, inputs, clicks,
    hasWitness: !!globalThis[Symbol.for('agent-herder.chatgpt.submission')],
    draft: document.querySelector('textarea').value,
  })), {inventoryReads: 1, inputs: 0, clicks: 0, hasWitness: false, draft: ''});
});

test('provider rate limiting after the click never reports a definite refusal', async t => {
  const {page, call} = await fixture(t);
  const ticket = 'rate-limited-receipt';
  const before = (await call('baseline', {ticket})).value;
  assert.equal((await call('fill', {ticket})).value, true);
  assert.equal((await call('click', {ticket})).value, true);
  await page.evaluate(() => {
    history.replaceState({}, '', '/c/fresh');
    const original = window.fetch;
    window.fetch = async path => new URL(path, location.origin).pathname === '/backend-api/conversations/fresh'
      ? new Response(null, {status: 429}) : original(path);
  });
  const result = await call('receipt', {ticket, before});
  assert.equal(result.error, 'provider');
  assert.equal(result.status, 429);
  assert.equal(result.reason, undefined);
  assert.equal(await page.evaluate(() => clicks), 1);
});

async function networkFixture(t, kind = 'accepted') {
  const ctx = await fixture(t);
  await ctx.page.evaluate(kind => {
    const provider = window.fetch;
    window.inventoryReads = window.historyReads = window.sitePosts = 0;
    window.siteBody = null;
    window.fetch = (input, init) => {
      const url = new URL(typeof input === 'string' ? input : input.url, location.origin);
      if (url.pathname === '/backend-api/conversations') {
        inventoryReads++;
        return Promise.resolve(new Response(null, {status: 429}));
      }
      if (/^\/backend-api\/(?:f\/)?conversation$/.test(url.pathname) && init?.method === 'POST') {
        sitePosts++;
        const values = kind === 'error'
          ? [{conversation_id: 'fresh'}, {error: {message: 'private provider detail'}}]
          : [{conversation_id: 'fresh', message: {id: 'assistant-new', author: {role: 'assistant'},
              metadata: {parent_id: kind === 'wrong-parent' ? 'other-input' : 'input-new'},
              status: 'in_progress', content: {content_type: 'text', parts: ['']}}}];
        return Promise.resolve(new Response(values.map(value => 'data: ' + JSON.stringify(value) + '\n\n').join('')));
      }
      if (url.pathname.startsWith('/backend-api/conversation')) historyReads++;
      return provider(input, init);
    };
    window.siteFetch = window.fetch;
    document.querySelector('form').addEventListener('submit', () => {
      if (kind === 'missing') return;
      const body = JSON.stringify({action: 'next', parent_message_id: 'root-new', messages: [{
        id: 'input-new', author: {role: 'user'}, content: {content_type: 'text', parts: ['same prompt']},
      }]});
      window.siteDone = fetch('/backend-api/f/conversation', {method: 'POST', body})
        .then(response => response.text()).then(value => {
          siteBody = value;
          history.replaceState({}, '', '/c/fresh');
        });
    });
  }, kind);
  return ctx;
}

test('network first-send proof reads the original POST and confirms admission without inventory or a final', async t => {
  const {page, call} = await networkFixture(t);
  const ticket = 'network-first-send';
  const before = (await call('baseline', {ticket, firstSendProof: 'network'})).value;
  assert.deepEqual(before, []);
  assert.equal((await call('fill', {ticket})).value, true);
  assert.equal((await call('click', {ticket})).value, true);
  await page.evaluate(() => siteDone);
  const receipt = await call('receipt', {ticket, before});
  assert.deepEqual(receipt.value, {id: 'fresh', messageId: 'input-new'});
  assert.deepEqual(await page.evaluate(() => ({
    inventoryReads, historyReads, sitePosts, clicks,
    restored: fetch === siteFetch,
    originalReadable: siteBody.includes('in_progress'),
  })), {inventoryReads: 0, historyReads: 0, sitePosts: 1, clicks: 1, restored: true, originalReadable: true});
  assert.equal((await call('click', {ticket})).value, false);
  assert.equal(await page.evaluate(() => sitePosts), 1);
  assert.doesNotMatch(JSON.stringify(receipt), /accessToken|private provider|parts|in_progress/);
});

test('missing, error-only and conflicting network evidence never authorizes another click', async t => {
  for (const kind of ['missing', 'error', 'wrong-parent']) {
    const {page, call} = await networkFixture(t, kind);
    const ticket = 'network-' + kind;
    const before = (await call('baseline', {ticket, firstSendProof: 'network'})).value;
    assert.deepEqual(before, []);
    assert.equal((await call('fill', {ticket})).value, true);
    assert.equal((await call('click', {ticket})).value, true);
    await page.evaluate(() => window.siteDone);
    const receipt = await call('receipt', {ticket, before});
    if (kind === 'missing') assert.deepEqual(receipt.value, {id: null, messageId: null});
    else assert.equal(receipt.error, 'preflight');
    assert.equal(receipt.reason, undefined, 'post-click uncertainty is not a definite refusal');
    assert.equal((await call('click', {ticket})).value, false);
    assert.deepEqual(await page.evaluate(() => [inventoryReads, historyReads, clicks, sitePosts]),
      [0, 0, 1, kind === 'missing' ? 0 : 1]);
    assert.doesNotMatch(JSON.stringify(receipt), /private provider/);
  }
});

test('network first-send refuses attachments added after its text-only baseline', async t => {
  const {page, call} = await networkFixture(t);
  const ticket = 'network-no-attachment';
  assert.deepEqual((await call('baseline', {ticket, firstSendProof: 'network'})).value, []);
  const result = await call('fill', {ticket, attachments: [{
    name: 'file.txt', mime_type: 'text/plain', data_base64: 'ZmlsZQ==',
  }]});
  assert.equal(result.value, false);
  assert.equal(result.reason, 'chatgpt_fill_attachments_changed');
  assert.deepEqual(await page.evaluate(() => [inputs, clicks, sitePosts, inventoryReads]), [0, 0, 0, 0]);
});

test('network receipts retain account, route and attempt binding', async t => {
  for (const mismatch of ['scope', 'ticket', 'route']) {
    const {page, call} = await networkFixture(t);
    const ticket = 'network-bound-' + mismatch;
    const before = (await call('baseline', {ticket, firstSendProof: 'network'})).value;
    assert.equal((await call('fill', {ticket})).value, true);
    assert.equal((await call('click', {ticket})).value, true);
    await page.evaluate(() => window.siteDone);
    const args = {ticket, before};
    if (mismatch === 'scope') args.scope = 'unrelated-account';
    if (mismatch === 'ticket') args.ticket = 'unrelated-attempt';
    if (mismatch === 'route') await page.evaluate(() => history.replaceState({}, '', '/c/other'));
    const receipt = await call('receipt', args);
    assert.equal(receipt.error, mismatch === 'scope' ? 'account' : 'preflight');
    assert.equal(receipt.reason, undefined);
    assert.equal(receipt.value, undefined);
    assert.equal((await call('click', {ticket})).value, false);
    assert.deepEqual(await page.evaluate(() => [inventoryReads, historyReads, clicks, sitePosts]), [0, 0, 1, 1]);
  }
});

test('missing observer cannot silently downgrade the selected network strategy', async t => {
  const {page} = await networkFixture(t);
  const result = await page.evaluate('(' + native + ')(' + composer + ',' + JSON.stringify({
    op: 'baseline', id: null, text, scope, ticket: 'network-no-observer', firstSendProof: 'network',
  }) + ')');
  assert.equal(result.error, 'preflight');
  assert.equal(result.reason, 'chatgpt_baseline_state_changed');
  assert.equal(await page.evaluate(() => !!globalThis[Symbol.for('agent-herder.chatgpt.submission')]), false);
  assert.deepEqual(await page.evaluate(() => [inputs, clicks, sitePosts, inventoryReads]), [0, 0, 0, 0]);
});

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
