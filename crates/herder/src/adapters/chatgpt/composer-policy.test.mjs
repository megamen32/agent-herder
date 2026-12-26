// Pure decisions only: no DOM, browser, timer, network or model.
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {test} from 'node:test';
import {runInNewContext} from 'node:vm';

const source = await readFile(new URL('composer.js', import.meta.url), 'utf8');
test('cleanup requires every observed guard and exact nonblank text', () => {
  const state = {editor: true, form: true, clean: true, settled: true, focused: true, selected: true, account: true};
  assert.equal(composer.allowClear(state, ' prior', ' prior'), true);
  for (const key of Object.keys(state)) assert.equal(composer.allowClear({...state, [key]: false}, 'a', 'a'), false);
  for (const [text, prior] of [['a', 'a '], [' ', ' '], ['', undefined]]) assert.equal(composer.allowClear(state, text, prior), false);
});
test('fresh baseline uses only prior evidence, even when the new prompt matches', async () => {
  for (const [priorHomes, value, allowed, reason, clearBefore = Number.MAX_SAFE_INTEGER] of [
    [['prior'], 'prior', false, 'draft_present', 1],
    [[], 'new', false, 'draft_foreign'], [['prior'], 'new', false, 'draft_foreign'],
    [['prior'], 'prior ', false, 'draft_foreign'], [['newest', 'prior'], 'prior', true],
  ]) {
    const form = {querySelector: () => null};
    const editor = {value, closest: () => form, getAttribute: () => null, focus() {},
      select() { this.selectionStart = 0; this.selectionEnd = value.length; }};
    const mode = {innerText: 'Chat', getAttribute: () => null};
    const document = {activeElement: editor, querySelector: () => null,
      querySelectorAll: selector => selector === 'button' ? [mode] : [],
      execCommand(command) { assert.equal(command, 'delete'); editor.value = ''; }};
    const run = runInNewContext(source + '\nuseChatGptComposer', {document, navigation: {}, setTimeout: f => f()});
    const result = run({op: 'baseline', scope: 'one', id: null, text: 'new', priorHomes, clearBefore}, {
      exact: () => true, surface: () => ({editor, buttons: []}), sameAccount: async () => true,
      visible: () => true, firstInventory: read => read(), list: async () => ({items: []}), fail: (_, reason) => { throw Error(reason); }});
    if (allowed) assert.equal((await result).length, 0);
    else await assert.rejects(result, new RegExp(reason));
    assert.equal(editor.value, allowed ? '' : value);
  }
});
test('a leftover of a refused fill is taken out of the chat it was typed into, and of no other', async () => {
  for (const [id, shown, expected] of [['chat', 'chat', true], ['chat', 'other', false], [null, 'chat', false]]) {
    const form = {querySelector: () => null};
    const editor = {value: 'ours', closest: () => form, getAttribute: () => null, focus() {},
      select() { this.selectionStart = 0; this.selectionEnd = this.value.length; }};
    const document = {activeElement: editor, querySelector: () => null, querySelectorAll: () => [],
      execCommand() { editor.value = ''; }};
    const run = runInNewContext(source + '\nuseChatGptComposer', {document, setTimeout: f => f()});
    const result = await run({op: 'clearDraft', scope: 'one', id, text: 'ours'}, {exact: target => target === shown,
      surface: () => ({editor, buttons: []}), sameAccount: async () => assert.fail('native already authenticated explicit cleanup')});
    assert.equal(result, expected, `${id} on ${shown}`);
    assert.equal(editor.value, expected ? '' : 'ours');
  }
});
test('home cleanup rechecks the selected editor immediately before delete', async () => {
  for (const change of ['foreign', 'attachment', 'route', 'selection', 'retyped', 'none']) {
    let route = true, attached = false, deletes = 0;
    const form = {querySelector: () => attached};
    const editor = {value: 'prior', closest: () => form, getAttribute: () => null, focus() {},
      select() {
        this.selectionStart = 0;
        this.selectionEnd = change === 'selection' ? 1 : this.value.length;
        if (change === 'foreign') this.value = 'other';
        if (change === 'attachment') attached = true;
        if (change === 'route') route = false;
      }};
    const document = {activeElement: editor, querySelector: () => null, querySelectorAll: () => [],
      execCommand() { deletes++; editor.value = ''; }};
    const run = runInNewContext(source + '\nuseChatGptComposer', {document, setTimeout: f => { if (change === 'retyped') editor.value = 'prior'; f(); }});
    const result = await run({op: 'clearDraft', scope: 'one', id: null, text: 'prior'}, {
      exact: () => route, surface: () => ({editor, buttons: []}), sameAccount: async () => assert.fail('native already authenticated explicit cleanup')});
    const deleted = change === 'none' || change === 'retyped';
    assert.equal(deletes, Number(deleted), change);
    assert.equal(result, deleted);
    if (change === 'retyped') assert.equal(editor.value, 'prior');
  }
});
const composer = runInNewContext('(() => {\n' + source + '\nreturn useChatGptComposer;\n})()', Object.create(null));
test('insertion command preserves text and escapes multiline HTML', () => {
  for (const [text, command, value] of [
    ['a<&>', 'insertText', 'a<&>'], ['a\nb', 'insertHTML', 'a<br>b'],
    ['<&>\nx', 'insertHTML', '&lt;&amp;&gt;<br>x'], ['a\n\n&<b>', 'insertHTML', 'a<br><br>&amp;&lt;b&gt;'],
  ]) {
    const result = composer.insertCommand(text);
    assert.equal(result.command, command); assert.equal(result.value, value);
  }
});
test('pressed modes identify chat and work', () => {
  for (const [selected, expected] of [[[], 'chat'], [['Чат'], 'chat'], [['Работа'], 'work'],
    [['Work'], 'work'], [['Чат', 'Работа'], null], [['Что-то'], null]])
    assert.equal(composer.pressedMode(selected), expected);
});
test('chat toggle selection is exact and visible', () => {
  const toggle = (text, visible = true) => ({text, visible});
  const chat = toggle('Чат');
  for (const [items, expected] of [[[toggle('Работа'), chat], chat], [[toggle('ChatGPT')], null],
    [[toggle('Чат и приложения')], null], [[toggle('Чат', false)], null], [[], null]])
    assert.equal(composer.chatToggle(items), expected);
});
test('baseline switches a work-mode home composer to chat', async () => {
  let work = true;
  const button = (text, attrs = {}) => ({innerText: text, getAttribute: key => attrs[key] ?? null});
  const switcher = button('ChatGPT', {'aria-label': 'Переключить режим, текущий режим: ChatGPT'});
  const chat = button('Чат'); const job = button('Работа');
  chat.getAttribute = key => key === 'aria-pressed' ? String(!work) : null;
  job.getAttribute = key => key === 'aria-pressed' ? String(work) : null;
  chat.click = () => { work = false; };
  const form = {querySelector: () => null};
  const editor = {value: '', closest: () => form, getAttribute: () => null};
  const document = {querySelector: () => null, querySelectorAll: selector =>
    selector === 'button' ? [switcher, chat, job] : selector === 'button[aria-pressed]' ? [chat, job] :
      selector === 'button[aria-pressed="true"]' ? [work ? job : chat] : []};
  const run = runInNewContext(source + '\nuseChatGptComposer', {document, navigation: {}, setTimeout: f => f()});
  await run({op: 'baseline', scope: 'one', id: null, text: 'hello'}, {
    exact: () => true, surface: () => ({editor, buttons: []}), sameAccount: async () => true,
    visible: () => true, firstInventory: read => read(), list: async () => ({items: []}), fail: (_, reason) => { throw Error(reason); }});
  assert.equal(work, false);
});
test('a missing mode switch sends as is; a present one must say Chat', () => {
  for (const [name, present, mode, pin, expected] of [
    ['switch removed by the site', false, null, true, 'proceed'],
    ['switch removed inside a conversation', false, null, false, 'proceed'],
    ['already Chat', true, 'chat', true, 'proceed'],
    ['already Chat inside a conversation', true, 'chat', false, 'proceed'],
    ['Work on a new chat', true, 'work', true, 'switch'],
    ['Work inside a conversation', true, 'work', false, 'refuse'],
    ['unreadable switch', true, null, true, 'refuse'],
  ]) assert.equal(composer.chatModeDecision({present, mode, pin}), expected, name);
});
test('a composer without the mode switch proceeds without waiting', async () => {
  const form = {querySelector: () => null};
  const editor = {value: '', closest: () => form, getAttribute: () => null};
  const document = {querySelector: () => null, querySelectorAll: () => []};
  const run = runInNewContext(source + '\nuseChatGptComposer', {document, navigation: {},
    setTimeout: () => assert.fail('waited for a mode switch')});
  assert.deepEqual(await run({op: 'baseline', scope: 'one', id: null, text: 'hello'}, {
    exact: () => true, surface: () => ({editor, buttons: []}), sameAccount: async () => true,
    visible: () => true, firstInventory: read => read(), list: async () => ({items: []}), fail: (_, reason) => { throw Error(reason); }}).then(users => users.length), 0);
});
test('a send is neither held nor refused when the mode switch is gone', async () => {
  let clicked = 0, listener;
  const form = {querySelector: () => null, addEventListener() {}};
  const editor = {innerText: '', textContent: '', closest: () => form, getAttribute: () => null,
    focus() { document.activeElement = this; }, addEventListener(_, fn) { listener = fn; }, removeEventListener() {}};
  const button = {form, getAttribute: key => key === 'type' ? 'submit' : null, click() { clicked++; }};
  const document = {querySelector: () => null, querySelectorAll: () => [], addEventListener() {},
    execCommand(_, __, value) { editor.innerText = editor.textContent = value; listener(); }};
  const run = runInNewContext(source + '\nuseChatGptComposer', {document, navigation: {addEventListener() {}},
    AbortController, setTimeout: () => assert.fail('waited for a mode switch')});
  const api = {exact: () => true, surface: () => ({editor, buttons: [button]}), sameAccount: async () => true,
    visible: () => true, firstInventory: read => read(), list: async () => ({items: []}), fail: (_, reason) => { throw Error(reason); }};
  const request = {scope: 'one', id: null, text: 'hello', ticket: 'ticket'};
  assert.equal((await run({...request, op: 'baseline'}, api)).length, 0);
  assert.equal(await run({...request, op: 'fill'}, api), true);
  assert.equal(await run({...request, op: 'click'}, api), true);
  assert.equal(clicked, 1);
});
test('a fill retries while a fresh editor ignores the insert and gives up only after the last try', async () => {
  for (const [ignored, filled] of [[0, true], [3, true], [50, 'refused:input_ignored']]) {
    let listener, calls = 0;
    const form = {querySelector: () => null, addEventListener() {}};
    const editor = {innerText: '', textContent: '', closest: () => form, getAttribute: () => null,
      focus() { document.activeElement = this; }, addEventListener(_, fn) { listener = fn; }, removeEventListener() {}};
    const button = {form, getAttribute: key => key === 'type' ? 'submit' : null, click() {}};
    const document = {querySelector: () => null, querySelectorAll: () => [], addEventListener() {},
      execCommand(_, __, value) { if (++calls > ignored) { editor.innerText = editor.textContent = value; listener(); } }};
    const run = runInNewContext(source + '\nuseChatGptComposer', {document, navigation: {addEventListener() {}},
      AbortController, setTimeout: f => f()});
    const api = {exact: () => true, surface: () => ({editor, buttons: [button]}), sameAccount: async () => true,
      visible: () => true, firstInventory: read => read(), list: async () => ({items: []}), fail: (_, reason) => { throw Error(reason); }};
    const request = {scope: 'one', id: null, text: 'hello', ticket: 'ticket'};
    await run({...request, op: 'baseline'}, api);
    assert.equal(await run({...request, op: 'fill'}, api), filled, `ignored ${ignored}`);
  }
});
test('Chrome paragraphs preserve blank lines and code indentation without flattening rich drafts', () => {
  const p = textContent => ({tagName: 'P', textContent, children: textContent ? [] : [{tagName: 'BR'}]});
  const childNodes = [p('Код'), p(''), p('  a < b')];
  const editor = {childNodes, innerText: 'Код\n\n\n\n  a < b'};
  assert.equal(composer.draft(editor), 'Код\n\n  a < b');
  childNodes[2].children.push({tagName: 'IMG'});
  assert.equal(composer.draft(editor), editor.innerText);
});
test('CDP paragraphs keep exact Unicode and generated URL labels, not arbitrary rich content', () => {
  const url = 'https://example.org/web-ui/logs?mode=full';
  const link = {tagName:'SPAN', textContent:url, innerText:url,
    hasAttribute: name => name === 'data-rich-text-generated-autolink',
    getAttribute: name => name === 'text-link-href' ? url : null};
  const line = `Проверь «Логи…» ('tool -o json') / route=x. ${'Длинная строка '.repeat(14)}`;
  const p = (textContent, children=[]) => ({tagName:'P', textContent, children});
  for (const [child, plain] of [[link,true], [{...link,hasAttribute:()=>false},false],
    [{...link,getAttribute:()=>url+'/other'},false], [{...link,innerText:'alias'},false],
    [{...link,tagName:'IMG'},false], [{tagName:'BR'},false]]) {
    const lines = [p('1) '+line),p('',[{tagName:'BR'}]),p(`2) ${url} ${line}`,[child]),p('3) '+line)];
    const innerText = lines.map(l=>l.textContent).join('\n\n');
    assert.equal(composer.draft({childNodes:lines, innerText}), plain ? lines.map(l=>l.textContent).join('\n') : innerText);
  }
});
test('multiline fill inserts HTML and verifies the draft', async () => {
  const text = 'a<&\nb'; let listener; let call;
  const form = {querySelector: () => null, addEventListener() {}};
  const editor = {innerText: '', textContent: '', closest: () => form, getAttribute: () => null,
    focus() { document.activeElement = this; }, addEventListener(_, fn) { listener = fn; }, removeEventListener() {}};
  const button = {form, getAttribute: key => key === 'type' ? 'submit' : null};
  const mode = {innerText: 'Chat', getAttribute: () => null};
  const document = {querySelector: () => null, querySelectorAll: selector => selector === 'button' ? [mode] : [],
    execCommand(command, _, value) { call = [command, value]; editor.innerText = text; editor.textContent = text; listener(); }};
  const run = runInNewContext(source + '\nuseChatGptComposer', {document, navigation: {}, AbortController, setTimeout: f => f()});
  const api = {exact: () => true, surface: () => ({editor, buttons: [button]}), sameAccount: async () => true,
    visible: () => true, firstInventory: read => read(), list: async () => ({items: []}), fail: (_, reason) => { throw Error(reason); }};
  const request = {scope: 'one', id: null, text, ticket: 'ticket'};
  await run({...request, op: 'baseline'}, api);
  assert.equal(await run({...request, op: 'fill'}, api), true);
  assert.deepEqual(call, ['insertHTML', 'a&lt;&amp;<br>b']);
});

test('a fresh home editor can appear before its busy control settles', () => {
  for (const [home, editor, busy, wait] of [
    [true, true, true, true], [true, true, false, false],
    [false, true, true, false], [false, false, false, true],
  ]) assert.equal(composer.waitForComposer(home, {editor, busy}), wait);
});

test('a fresh home editor that is in the DOM but not yet usable is still waited for', () => {
  // [home, editor, busy, usable, wait]: usable = controls(target).editor exists (form present, not disabled).
  for (const [home, editor, busy, usable, wait] of [
    [true, true, false, false, true],   // hydrating: editor visible, no form or still disabled
    [true, true, false, true, false],   // settled
    [true, false, false, true, true],   // no editor yet
    [false, true, false, false, false], // an existing conversation keeps its old, immediate decision
    [true, true, true, true, true],
  ]) assert.equal(composer.waitForComposer(home, {editor, busy}, usable), wait, JSON.stringify({home, editor, busy, usable}));
});

test('baseline identifies the first blocker without exposing composer content', () => {
  for (const [facts, expected] of [
    [[false, false, false, false], 'editor_unavailable'],
    [[true, false, true, false], 'draft_present'],
    [[true, true, false, false], 'attachments_pending'],
    [[true, true, true, true], 'attempt_pending'],
    [[true, true, true, false], null],
  ]) assert.equal(composer.baselineBlocker(...facts), expected);
});

const ready = {sameAttempt: true, outsideSend: false, contextValid: true, ready: true, expired: false};
for (const [name, overrides, expected] of [
  ['ready', {}, 'ready'],
  ['waiting for picker', {ready: false}, 'wait'],
  ['picker deadline', {ready: false, expired: true}, 'refuse'],
  ['picker present at deadline', {expired: true}, 'ready'],
  ['changed context', {contextValid: false}, 'refuse'],
  ['another attempt', {sameAttempt: false}, 'refuse'],
  ['outside send while waiting', {outsideSend: true, ready: false}, 'unknown'],
  ['outside send at deadline', {outsideSend: true, ready: false, expired: true}, 'unknown'],
  ['outside send before ready', {outsideSend: true}, 'unknown'],
  ['outside send changed the context', {outsideSend: true, contextValid: false}, 'unknown'],
  ['another attempt owns outside send', {sameAttempt: false, outsideSend: true}, 'refuse'],
]) {
  test('attachment preflight: ' + name, () => {
    assert.equal(typeof composer.attachmentPreflightDecision, 'function');
    const facts = Object.freeze({...ready, ...overrides});
    assert.equal(composer.attachmentPreflightDecision(facts), expected);
  });
}

const releasable = {sameAttempt: true, outsideSend: false, definiteFailure: true,
  sameReservation: true, contextReady: true, captured: false, changed: false,
  hasFiles: false, hasPreview: false};
for (const [name, overrides, expected] of [
  ['definite refusal with untouched reservation', {}, 'release'],
  ['unknown upload outcome', {definiteFailure: false}, 'keep'],
  ['another attempt', {sameAttempt: false}, 'keep'],
  ['replaced input or marker', {sameReservation: false}, 'keep'],
  ['draft, route, editor, start or network changed', {contextReady: false}, 'keep'],
  ['captured files even after FileList was cleared', {captured: true}, 'keep'],
  ['changed selection', {changed: true}, 'keep'],
  ['uncertain capture observation', {captured: undefined}, 'keep'],
  ['files remain', {hasFiles: true}, 'keep'],
  ['preview remains', {hasPreview: true}, 'keep'],
  ['outside send', {outsideSend: true}, 'unknown'],
  ['outside send and changed context', {outsideSend: true, contextReady: false}, 'unknown'],
  ['outside send and unknown upload', {outsideSend: true, definiteFailure: false}, 'unknown'],
  ['another attempt owns outside send', {sameAttempt: false, outsideSend: true}, 'keep'],
]) {
  test('upload reservation: ' + name, () => {
    assert.equal(typeof composer.uploadReservationDecision, 'function');
    const facts = Object.freeze({...releasable, ...overrides});
    assert.equal(composer.uploadReservationDecision(facts), expected);
  });
}

test('receipt binding accepts only the uninterrupted new route from this send', () => {
  const base = {target: 'a', route: 'a', known: false, interrupted: false, outsideSend: false};
  for (const [changes, ok] of [[{}, true], [{route: 'b'}, false], [{route: null}, false],
    [{outsideSend: true}, false], [{interrupted: true}, false], [{known: true}, false]])
    assert.equal(composer.firstSendBound({...base, ...changes}), ok);
});
test('first-send receipt after unknown requires this navigation, fresh history and the exact prompt', async () => {
  const clicked = 1797263243246, route = 'new-chat';
  const known = new Set(Array.from({length: 100}, (_, i) => `known-${i}`));
  for (const [name, delta, valid] of [
    ['old conversation outside first 100', {age: 86400}, false],
    ['same visible URL without navigation', {route: null}, false],
    ['parallel identical prompt in another tab', {ticket: 'other'}, false],
    ['parallel unrelated conversation added', {complete: true}, true],
    ['different prompt', {text: 'other'}, false],
    ['same attempt after unknown', {}, true],
  ]) {
    const context = {location: {pathname: '/c/' + route}};
    context[Symbol.for('agent-herder.chatgpt.submission')] = {target: null, scope: 'a', ticket: 'mine',
      clicked, route, expected: [], known, complete: false, ...delta};
    const run = runInNewContext(source + '\nuseChatGptComposer', context);
    const time = clicked / 1000 - (delta.age ?? 0);
    const api = {exact: id => id === route, validId: Boolean, sameAccount: async () => true,
      conversation: async () => [{id: 'input', author: {role: 'user'}, create_time: time}],
      newestFirst: rows => rows, filesOf: () => [], messageText: () => delta.text ?? 'same',
      list: async () => ({items: [{id: route, create_time: time}, {id: 'parallel'}], total: 2}),
      fail: reason => { throw Error(reason); }};
    const req = {id: null, scope: 'a', ticket: 'mine', before: [], text: 'same'};
    if (delta.route === null) assert.equal(await run({...req, op: 'witness'}, api), null);
    const result = run({...req, op: 'receipt', observedId: route}, api);
    if (valid) assert.equal((await result).messageId, 'input', name);
    else await assert.rejects(result, /preflight/, name);
  }
});
test('first-send witness accepts the observed new route with full or partial inventory', () => {
  const route = 'fresh';
  const facts = {ticketMatches: true, scopeMatches: true, targetMatches: true, target: null, clicked: true,
    interrupted: false, route, knownRoute: false, locationMatches: true, complete: true};
  for (const [name, overrides, expected] of [
    ['complete inventory, new route', {}, route],
    ['partial inventory, new route', {complete: false}, route],
    ['unknown coverage, new route', {complete: undefined}, route],
    ['complete inventory, known route', {knownRoute: true}, null],
    ['partial inventory, known route', {complete: false, knownRoute: true}, null],
    ['different ticket', {ticketMatches: false}, null],
    ['different scope', {scopeMatches: false}, null],
    ['different target', {targetMatches: false}, null],
    ['existing conversation target', {target: 'existing'}, null],
    ['send not clicked', {clicked: false}, null],
    ['navigation interrupted', {interrupted: true}, null],
    ['no route observed', {route: null}, null],
    ['different location path', {locationMatches: false}, null],
  ]) assert.equal(composer.firstSendWitnessRoute({...facts, ...overrides}), expected, name);
});

test('partial-inventory first-send receipt allows clock skew in either direction', () => {
  const clickedMs = 1797263243246;
  const allowanceMs = 3 * 60 * 1000;
  const facts = {conversationCreated: '2026-12-14T15:47:22.323198Z', messageCreated: 1797263243.319,
    clickedMs, allowanceMs};
  for (const [name, overrides, expected] of [
    ['live trace', {}, true],
    ['provider clock behind', {conversationCreated: (clickedMs - allowanceMs) / 1000,
      messageCreated: (clickedMs - allowanceMs + 73) / 1000}, true],
    ['provider clock ahead', {conversationCreated: (clickedMs + allowanceMs - 73) / 1000,
      messageCreated: (clickedMs + allowanceMs) / 1000}, true],
    ['old conversation', {conversationCreated: '2026-12-14T15:30:00Z'}, false],
    ['old user message', {messageCreated: (clickedMs - allowanceMs - 1) / 1000}, false],
    ['future conversation', {conversationCreated: (clickedMs + allowanceMs + 1) / 1000}, false],
    ['future user message', {messageCreated: (clickedMs + allowanceMs + 1) / 1000}, false],
    ['microseconds parsed at the boundary', {allowanceMs: 923}, true],
    ['microseconds parsed outside the boundary', {allowanceMs: 922}, false],
    ['missing conversation time', {conversationCreated: undefined}, false],
    ['null conversation time', {conversationCreated: null, clickedMs: 1, messageCreated: 0.001}, false],
    ['invalid conversation time', {conversationCreated: 'invalid'}, false],
    ['non-finite conversation time', {conversationCreated: Infinity}, false],
    ['missing user message time', {messageCreated: null}, false],
    ['non-finite user message time', {messageCreated: NaN}, false],
    ['missing click time', {clickedMs: undefined}, false],
    ['non-finite click time', {clickedMs: Infinity}, false],
  ]) assert.equal(composer.firstSendReceiptFresh({...facts, ...overrides}), expected, name);
});
test('an unconfirmed click blocks the tab only until it is old enough', () => {
  const clicked = 1_000_000, old = clicked + 120_000;
  for (const [state, expected] of [
    [{}, false],
    [{outsideSend: true, nowMs: old * 9}, true],
    [{batchPending: true, nowMs: old * 9}, true],
    [{clicked, confirmed: true, nowMs: clicked + 1}, false],
    [{clicked, nowMs: clicked + 1}, true],
    [{clicked, nowMs: old - 1}, true],
    [{clicked, nowMs: old}, false],
    [{clicked, nowMs: old * 9}, false],
    [{clicked: true, nowMs: old * 9}, true],
  ]) assert.equal(composer.submissionUnsettled(state), expected, JSON.stringify(state));
});
test('a click is settled once the page accepted a newer user message', () => {
  const clicked = 1_000, nowMs = 5_000;
  assert.equal(composer.landedSince(new Set(['a']), ['a']), false);
  assert.equal(composer.landedSince(new Set(['a']), ['a', 'b']), true);
  assert.equal(composer.landedSince(undefined, ['b']), false);
  for (const [state, expected] of [
    [{clicked, nowMs}, true],
    [{clicked, nowMs, landed: true}, false],
    [{clicked, nowMs, confirmed: true}, false],
    [{clicked, nowMs: clicked + 120_000}, false],
    [{clicked, nowMs, landed: true, outsideSend: true}, true],
    [{clicked, nowMs, landed: true, batchPending: true}, true],
  ]) assert.equal(composer.submissionUnsettled(state), expected, JSON.stringify(state));
});

// The page's own suggestion lives in an inert ProseMirror widget inside the editor (live 22.12, pro100: "продолжай" +
// "Press Tab to accept" made every deliver into the chat refuse with draft_present).
const text = data => ({nodeType: 3, data});
const node = (tag, attrs, children = []) => ({
  nodeType: 1, tagName: tag, children: children.filter(child => child.nodeType === 1), childNodes: children,
  classList: {contains: name => (attrs.class ?? '').split(' ').includes(name)},
  hasAttribute: name => name in attrs, getAttribute: name => attrs[name] ?? null,
  get textContent() { return children.map(child => child.nodeType === 3 ? child.data : child.textContent).join(''); },
  get innerText() { return this.textContent; },
});
const suggestion = () => node('SPAN', {class: 'select-none ProseMirror-widget', 'data-cumberbatch': '', inert: '', 'aria-hidden': 'true', contenteditable: 'false'},
  [node('SPAN', {}, [text('продолжай')]), node('SPAN', {}, [text('Press Tab to accept')])]);
const editorOf = paragraphs => {
  const editor = node('DIV', {contenteditable: 'true'}, paragraphs);
  editor.querySelector = selector => paragraphs.flatMap(p => p.children).find(child => selector.includes('.ProseMirror-widget') && child.classList.contains('ProseMirror-widget')) ?? null;
  return editor;
};
test('a suggestion of the page alone leaves the composer empty', () => {
  const editor = editorOf([node('P', {'data-empty-paragraph': 'true'}, [suggestion(), node('BR', {})])]);
  assert.equal(composer.isEmpty(editor), true);
  assert.equal(composer.composerText(editor), '');
  assert.equal(composer.draft(editor), '');
});
test('a real draft next to the suggestion is the draft, and only the draft', () => {
  const editor = editorOf([node('P', {}, [text('мой черновик'), suggestion()])]);
  assert.equal(composer.isEmpty(editor), false);
  assert.equal(composer.composerText(editor), 'мой черновик');
  assert.equal(composer.draft(editor), 'мой черновик');
});
test('our own text matches after typing even with the suggestion still shown', () => {
  const editor = editorOf([node('P', {}, [text('первая'), suggestion()]), node('P', {}, [text('вторая')])]);
  assert.equal(composer.draft(editor), 'первая\nвторая');
});
// The icon the site draws in front of every link is a widget too: a pasted prompt of several lines with a link read back
// without its line breaks and was refused (live 26.12, maha).
test('a text with a link and its icon keeps its line breaks', () => {
  const literal = (...parts) => node('SPAN', {'data-prompt-literal-paste': ''}, parts);
  const url = 'https://a.example/b_c';
  const icon = node('SPAN', {class: 'x ProseMirror-widget', 'aria-hidden': 'true', contenteditable: 'false'}, [node('SPAN', {})]);
  const link = node('SPAN', {'data-rich-text-generated-autolink': '', 'text-link-href': url}, [node('SPAN', {}, [literal(icon, text(url))])]);
  const br = () => node('BR', {}), last = () => node('BR', {class: 'ProseMirror-trailingBreak'});
  for (const [children, expected] of [
    [[literal(text('раз'), br(), br(), text('два'), br()), link, literal(br(), text('три'))], `раз\n\nдва\n${url}\nтри`],
    [[literal(text('см. ')), link, literal(br()), last()], `см. ${url}\n`],
    [[link], url],
  ]) {
    const editor = editorOf([node('P', {}, children)]);
    editor.querySelector = selector => selector.includes('.ProseMirror-widget') ? icon : null;
    assert.equal(composer.draft(editor), expected);
  }
});
test('a foreign draft is never confused with the suggestion and a plain value editor is unchanged', () => {
  assert.equal(composer.isEmpty({value: ''}), true);
  assert.equal(composer.isEmpty({value: 'чужой'}), false);
  assert.equal(composer.draft({value: 'чужой'}), 'чужой');
  assert.equal(composer.isEmpty(editorOf([node('P', {}, [text('чужой черновик')])])), false);
});
