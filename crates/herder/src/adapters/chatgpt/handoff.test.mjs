import test from 'node:test';
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {createHash, webcrypto} from 'node:crypto';
import vm from 'node:vm';

const [source, native] = await Promise.all(['handoff.js', 'native.js'].map(file => readFile(new URL(file, import.meta.url), 'utf8')));
// Rust sends the same vocabulary with every click.
const DISMISS = ['Cancel', 'Отмена', 'Close', 'Закрыть', 'Back', 'Назад', 'Skip', 'Пропустить', 'Dismiss'];

// A tiny DOM so the selector is checked on the markup ChatGPT rendered on
// 2026-12-15 (classes, inline styles and SVG bodies removed) without a browser.
class Element {
  constructor(tag, attrs = {}, parent = null) {
    this.tagName = tag.toUpperCase(); this.attrs = attrs; this.parentElement = parent; this.children = []; this.clicks = 0;
  }
  get disabled() { return this.hasAttribute('disabled'); }
  getAttribute(name) { return Object.hasOwn(this.attrs, name) ? this.attrs[name] : null; }
  hasAttribute(name) { return Object.hasOwn(this.attrs, name); }
  get textContent() { return this.children.map(child => typeof child === 'string' ? child : child.textContent).join(''); }
  get innerText() { return this.textContent; }
  contains(other) { for (; other; other = other.parentElement) if (other === this) return true; return false; }
  getClientRects() { return [{}]; }
  click() { this.clicks += 1; this.onclick?.(); }
  remove() { const siblings = this.parentElement?.children; const index = siblings?.indexOf(this); if (index > -1) siblings.splice(index, 1); }
  *walk() { for (const child of this.children) if (typeof child !== 'string') { yield child; yield* child.walk(); } }
  querySelectorAll(selector) { return [...this.walk()].filter(node => node.matches(selector)); }
  querySelector(selector) { return this.querySelectorAll(selector)[0] ?? null; }
  matches(selector) { return selector.split(',').some(part => chain(node => node.parentElement, this, part.trim())); }
  closest(selector) { for (let node = this; node; node = node.parentElement) if (node.matches(selector)) return node; return null; }
}
const compound = (node, part) => {
  const match = /^([a-z][\w-]*|\*)?((?:\[[^\]]*\])*)$/i.exec(part);
  if (!match || (match[1] && match[1] !== '*' && match[1].toUpperCase() !== node.tagName)) return false;
  return [...match[2].matchAll(/\[([^=\]]+)(?:="([^"]*)")?\]/g)].every(([, name, value]) =>
    node.hasAttribute(name) && (value === undefined || node.getAttribute(name) === value));
};
const chain = (up, node, part) => {
  const steps = part.split(/\s+/);
  for (let i = steps.length - 1; i >= 0; i -= 1, node = up(node)) if (!node || !compound(node, steps[i])) return false;
  return true;
};
const VOID = new Set(['BR', 'HR', 'IMG', 'INPUT', 'PATH', 'META', 'LINK']);
const parse = html => {
  const document = new Element('#document');
  let node = document;
  for (const token of html.match(/<!--[^]*?-->|<[^>]+>|[^<]+/g) ?? []) {
    // Comments and void elements (with their closing tags) take no place in the tree.
    const tag = /^<\/?([\w-]+)/.exec(token)?.[1].toUpperCase();
    if (token.startsWith('<!--') || VOID.has(tag)) continue;
    if (token.startsWith('</')) { node = node.parentElement ?? document; continue; }
    if (token.startsWith('<')) {
      const [, name, body] = /^<([\w-]+)([^>]*)>$/.exec(token);
      const attrs = Object.fromEntries([...body.matchAll(/([\w:-]+)(?:="([^"]*)")?/g)].map(([, key, value]) => [key, value ?? '']));
      const child = new Element(name, attrs, node);
      node.children.push(child);
      if (!body.trimEnd().endsWith('/')) node = child;
    } else node.children.push(token.replace(/&amp;/g, '&').replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&quot;/g, '"'));
  }
  return document;
};
// Values created inside the vm context have another Object.prototype.
const plain = value => value === null ? null : JSON.parse(JSON.stringify(value));
const append = (parent, html) => {
  const [node, ...more] = parse(html).children.filter(child => typeof child !== 'string');
  for (const child of [node, ...more]) { child.parentElement = parent; parent.children.push(child); }
  return node;
};

const M1 = '90e59d60-91ff-4635-a6a0-4c705558108f', M2 = 'f914d320-c6f1-4852-a00d-3da2a114d472';
const user = text => `<div data-user-message-bubble="true"><div class="markdown">${text}</div></div>`;
const button = (label, extra = '') => `<button type="button" data-color="primary" data-variant="outline" data-pill="" data-size="lg" data-d-component="button"${extra}><span><svg xmlns="http://www.w3.org/2000/svg" width="1em" viewBox="0 0 24 24"><path d="M0 0h24v24H0z"></path></svg></span><span> ${label}</span></button>`;
const turn = (id, controls = '') => `
<div data-final-response="" data-chatgpt-assistant-response="" data-content-search-unit-key="${M1}:2:assistant" data-chatgpt-search-message-ids="${id} 8f52170a">
 <div data-response-body="${id}">
  <div data-response-annotation-conversation="6b212387" data-response-annotation-target="${id}">
   <div data-markdown-text-style="assistant-message"><p>fallback</p></div>
   <div data-dil-source-message-id="${id}" data-chatgpt-copy-reference="0">
    <div>
     <div data-theme="dark">
      <div dir="auto" data-dil-response="" data-d-direction="col" data-dil-message-id="${id}">
       <div data-dil-response="" data-d-direction="col">Discovering Server-100 Hosts and Children</div>
       <p data-d-component="text"><code data-d-component="code">server-100</code> доступен через GPTAdmin. Для PR 1 сохраняю заданные границы.</p>
       <ul data-d-component="list" data-d-marker="bullet"><li data-d-component="list-item"><div data-d-component="label"><p data-d-component="text">Основной checkout содержит чужие незакоммиченные изменения.</p></div></li></ul>
       ${controls}
      </div>
     </div>
    </div>
   </div>
  </div>
 </div>
</div>`;
const running = `<div data-chatgpt-assistant-response=""><div data-turn-section="recap:initial"><div data-open="true"><div data-turn-transcript="live"><div data-talvt-turn-state="in_progress">
 <div data-dil-response="" data-d-direction="col"><button class="yAGmjAY0" data-d-component="pressable" aria-label="Retrieving Long-Running Job Results">Retrieving Long-Running Job Results</button></div>
 <div data-turn-response="label"><button type="button">Skip</button></div>
</div></div></div></div></div>`;
const handoffTurn = (label, extra = '') => turn(M1, button(label, extra));
const genUi = (label) => JSON.stringify([M1, label]);
const sandbox = (document, extra = {}) => vm.createContext({document, Date, ...extra});

test('the selector lists GenUI buttons only of the last finished assistant turn', async () => {
  const {handoffButtons, handoffKey} = await vm.runInContext(source + '\n;({handoffButtons, handoffKey})', sandbox(parse('')));
  const page = body => parse(`<main>${body}</main>`);
  const ok = label => [{key: handoffKey(M1, label), text: label, messageId: M1}];
  for (const [name, body, expected] of [
    ['Russian handoff button', handoffTurn('Продолжить разработку PR 1'), ok('Продолжить разработку PR 1')],
    ['English handoff button', handoffTurn('Continue with GPTAdmin'), ok('Continue with GPTAdmin')],
    ['two buttons in order', turn(M1, button('Продолжить') + button('Открыть PR')), [...ok('Продолжить'), ...ok('Открыть PR')]],
    ['ordinary buttons are not GenUI', turn(M1, button('Продолжить') + '<button type="button" aria-label="Copy"></button>'), ok('Продолжить')],
    ['stale handoff superseded by a user message', handoffTurn('Продолжить разработку PR 1') + user('Поправка к пункту 2 брифа') + turn(M2), []],
    ['stale handoff before a running turn', handoffTurn('Продолжить разработку PR 1') + user('делай') + running, null],
    ['running turn alone', user('Задача') + running, null],
    ['turn without the finish marker is still streaming', handoffTurn('Продолжить').replace(' data-final-response=""', ''), null],
    ['last turn is a user message', handoffTurn('Продолжить') + user('стоп'), null],
    ['answer without GenUI', user('Задача') + turn(M2), []],
    ['empty transcript', '', null],
    ['disabled handoff', handoffTurn('Продолжить', ' disabled'), []],
    ['aria-disabled handoff', handoffTurn('Продолжить', ' aria-disabled="true"'), []],
    ['button without any label', handoffTurn('Продолжить').replace('<span> Продолжить</span>', ''), []],
  ]) {
    assert.deepEqual(plain(handoffButtons(page(body))), expected, name);
  }
  assert.deepEqual(plain(handoffButtons(page(handoffTurn('Продолжить')), () => false)), [], 'hidden buttons are left out');
  const legacy = parse('<main><div data-message-author-role="user" data-message-id="u9">Задача</div>' +
    '<div data-message-author-role="assistant" data-message-id="a-legacy"><div data-dil-response=""><p>Готово</p>' +
    button('Resume work') + '</div></div></main>');
  assert.deepEqual(plain(handoffButtons(legacy)), [{key: handoffKey('a-legacy', 'Resume work'), text: 'Resume work', messageId: 'a-legacy'}], 'legacy message attributes');
});

test('the operation clicks one exact button once and answers only a dialog the click opened', async () => {
  const document = parse(`<main>${user('Задача')}${handoffTurn('Продолжить разработку PR 1')}</main>`);
  const context = sandbox(document);
  const op = await vm.runInContext(source + '\n;chatGptHandoff', context);
  let route = 'conv-1';
  const helpers = {exact: id => id === route, fail: reason => { throw new Error(reason); }, visible: () => true, pause: async () => {}};
  const key = genUi('Продолжить разработку PR 1');
  assert.deepEqual(plain(await op({op: 'handoff', id: 'conv-1'}, helpers)), [{key, text: 'Продолжить разработку PR 1', messageId: M1}]);
  await assert.rejects(op({op: 'handoff', id: 'other'}, helpers), /identity/, 'wrong conversation route');
  const target = document.querySelector('button[data-d-component="button"]');
  const main = () => document.querySelector('main');
  const click = (request = {}) => op({op: 'clickHandoff', id: 'conv-1', key, dismissLabels: DISMISS, ...request}, helpers);
  assert.deepEqual(plain(await click({key: genUi('Другая кнопка')})), {clicked: false, reason: 'missing'}, 'a key from another button never clicks');
  assert.equal(target.clicks, 0);

  // The click opens a confirmation dialog: its single non-dismissal GenUI button is pressed.
  target.onclick = () => append(main(), '<div role="dialog" aria-modal="true"><h2>Continue with higher intelligence?</h2>' +
    '<button type="button" data-d-component="button" data-color="secondary">Cancel</button>' +
    '<button type="button" data-d-component="button" data-color="primary">Continue</button></div>');
  assert.deepEqual(plain(await click()), {clicked: true, key, text: 'Продолжить разработку PR 1', confirmed: true});
  const dialog = document.querySelector('[role="dialog"]');
  assert.deepEqual([...dialog.querySelectorAll('button').map(node => node.clicks)], [0, 1]);
  assert.equal(target.clicks, 1);
  dialog.remove();
  assert.deepEqual(plain(await click()), {clicked: false, reason: 'already_clicked'}, 'a second caller inside the window never clicks twice');
  await vm.runInContext(`globalThis[Symbol.for('agent-herder.chatgpt.handoff')].clear()`, context);

  // A dialog that was open before the click belongs to someone else and is left alone.
  const foreign = append(main(), '<div role="dialog"><button type="button" data-d-component="button" data-color="primary">Delete chat</button></div>');
  target.onclick = null;
  assert.deepEqual(plain(await click()), {clicked: true, key, text: 'Продолжить разработку PR 1', confirmed: null});
  assert.equal(foreign.querySelector('button').clicks, 0);
  foreign.remove();
  await vm.runInContext(`globalThis[Symbol.for('agent-herder.chatgpt.handoff')].clear()`, context);

  // Nested dialog wrappers name one button twice: it is still a single candidate.
  target.onclick = () => append(main(), '<div aria-modal="true"><div role="dialog"><button data-d-component="button">Cancel</button>' +
    '<button data-d-component="button">Continue</button></div></div>');
  assert.deepEqual(plain(await click()), {clicked: true, key, text: 'Продолжить разработку PR 1', confirmed: true}, 'nested dialog wrappers');
  assert.equal(document.querySelector('[role="dialog"]').querySelectorAll('button')[1].clicks, 1);
  document.querySelector('[aria-modal]').remove();
  await vm.runInContext(`globalThis[Symbol.for('agent-herder.chatgpt.handoff')].clear()`, context);

  // A dialog of another chat that opened while the person navigated away is never confirmed.
  target.onclick = () => { append(main(), '<div role="dialog"><button data-d-component="button">Delete chat</button></div>'); route = 'conv-2'; };
  assert.deepEqual(plain(await click()), {clicked: true, key, text: 'Продолжить разработку PR 1', confirmed: false}, 'another chat is on screen');
  assert.equal(document.querySelector('[role="dialog"] button').clicks, 0);
  route = 'conv-1';
  document.querySelector('[role="dialog"]').remove();
  await vm.runInContext(`globalThis[Symbol.for('agent-herder.chatgpt.handoff')].clear()`, context);

  // A new dialog with two candidate buttons, or only a dismissal, is not guessed at.
  for (const [name, html] of [
    ['two candidates', '<div role="alertdialog"><button data-d-component="button">Continue</button><button data-d-component="button">Try faster</button></div>'],
    ['only a dismissal', '<div role="alertdialog"><button data-d-component="button">Отмена</button><button>Maybe later</button></div>'],
  ]) {
    target.onclick = () => append(main(), html);
    assert.deepEqual(plain(await click()), {clicked: true, key, text: 'Продолжить разработку PR 1', confirmed: false}, name);
    assert.ok(document.querySelector('[role="alertdialog"]').querySelectorAll('button').every(node => node.clicks === 0), name);
    document.querySelector('[role="alertdialog"]').remove();
    await vm.runInContext(`globalThis[Symbol.for('agent-herder.chatgpt.handoff')].clear()`, context);
  }
});

test('the expression the adapter sends runs inside native.js and returns the envelope Rust validates', async () => {
  // Same composition as native.rs: an IIFE around the operation, called by chatGptNative.
  const operation = '(() => {\n' + source + '\nreturn chatGptHandoff;\n})()';
  const expression = (op, args) => `/* herder.chatgpt.${op} */\n(${native})(${operation},\n${JSON.stringify(args)})`;
  const scope = createHash('sha256').update('acct').digest('hex');
  // The passive policy admit() attaches to a DOM-only read.
  const PIN = {maxAge: 30_000, reuse: 15_000};
  const open = (document, route) => {
    let fetches = 0;
    const context = vm.createContext({document, TextEncoder, crypto: webcrypto, performance, setTimeout, clearImmediate, setImmediate,
      location: {origin: 'https://chatgpt.com', pathname: route, href: 'https://chatgpt.com' + route, search: '', hash: ''},
      getComputedStyle: () => ({visibility: 'visible'}),
      fetch: async path => { fetches += 1; assert.equal(path, '/api/auth/session'); return Response.json({account: {id: 'acct'}, user: {id: 'user'}, accessToken: 'fixture'}); }});
    // rendered::prepare adds the operation name and the account scope before anything else.
    return {fetches: () => fetches, run: (op, args) => vm.runInContext(expression(op, {op, scope, ...args}), context)};
  };
  const M = '90e59d60-91ff-4635-a6a0-4c705558108f';
  const document = parse('<main></main>');
  document.documentElement = {dataset: {themeAccountId: 'acct', themeUserId: 'user'}};
  document.readyState = 'complete';
  const page = open(document, '/c/' + M);
  assert.deepEqual(plain(await page.run('handoff', {id: M, cachePolicy: PIN})), {origin: 'https://chatgpt.com', scope, value: null}, 'an empty chat');
  append(document.querySelector('main'), user('Задача') + handoffTurn('Продолжить разработку PR 1'));
  const key = JSON.stringify([M, 'Продолжить разработку PR 1']);
  assert.deepEqual(plain(await page.run('handoff', {id: M, cachePolicy: PIN})),
    {origin: 'https://chatgpt.com', scope, value: [{key, text: 'Продолжить разработку PR 1', messageId: M}]});
  assert.equal((await page.run('handoff', {id: 'another-chat', cachePolicy: PIN})).error, 'identity', 'another route is never read');
  const button = document.querySelector('button[data-d-component="button"]');
  button.onclick = () => append(document.querySelector('main'),
    '<div role="dialog" aria-modal="true"><button data-d-component="button" data-color="secondary">Cancel</button>' +
    '<button data-d-component="button" data-color="primary">Continue</button></div>');
  assert.deepEqual(plain(await page.run('clickHandoff', {id: M, key, dismissLabels: DISMISS})),
    {origin: 'https://chatgpt.com', scope, value: {clicked: true, key, text: 'Продолжить разработку PR 1', confirmed: true}});
  assert.equal(button.clicks, 1);
  // Neither looking nor clicking asks the site: the account the document names and the DOM are enough (a request of ours
  // is made only for a token that an own request of ours needs, and the handoff makes none).
  assert.equal(page.fetches(), 0);
});
