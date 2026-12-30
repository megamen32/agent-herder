import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import { runInNewContext } from 'node:vm';

const require = createRequire(import.meta.url);
const ts = require('typescript');
const read = name => readFileSync(new URL(name, import.meta.url), 'utf8');
const source = read('./web-chat.ts');
const js = ts.transpileModule(source.replace(/^export /gm, '').replace(/^default /gm, ''), {
  compilerOptions: { target: ts.ScriptTarget.ES2020, module: ts.ModuleKind.None },
}).outputText;
const json = value => JSON.parse(JSON.stringify(value));
const load = (globals = {}) => runInNewContext(`${js}\n;({ main, recipes, prepare, page, decision, receipt });`, globals);
const core = load();
const key = 'canary.1';
const args = { site: 'chatgpt', chatUrl: 'https://chatgpt.com/', from: 'test-agent', requestKey: key, text: 'Reply OK.' };

test('shipped workflow uses the tested bezbrowser-chat pure helpers verbatim', () => {
  const panel = read('./bezbrowser-chat.ts');
  for (const helper of ['dense', 'fresh']) {
    const start = panel.indexOf(`export const ${helper} `) >= 0 ? `export const ${helper} ` : `export function ${helper}(`;
    const line = panel.slice(panel.indexOf(start)).split(helper === 'dense' ? '\n' : '\n\n')[0].trim();
    assert.ok(source.includes(line), helper);
  }
});

test('plan validates the URL and attribution without trusting the page', () => {
  const prepared = core.prepare(args, core.recipes.chatgpt);
  const temporary = 'https://chatgpt.com/?temporary-chat=true';
  assert.equal(core.prepare({ ...args, chatUrl: temporary }, core.recipes.chatgpt).url, temporary);
  assert.ok(core.prepare({ ...args, chatUrl: `${temporary}&next=other` }, core.recipes.chatgpt).reason);
  assert.match(prepared.message, /^This message was written by agent test-agent, not by the account owner\.\nWeb-chat request: canary\.1\n/);
  for (const chatUrl of ['https://chatgpt.com.evil.example/', 'https://chatgpt.com@evil.example/',
    'https://chatgpt.com/?next=other', 'https://chatgpt.com/c/unconfigured']) {
    assert.ok(core.prepare({ ...args, chatUrl }, core.recipes.chatgpt).reason);
  }
  assert.match(core.prepare({ ...args, chatUrl: 'https://example.test/chan_01K4ayQ7qYfTLmGhWqt9sYCa' }).reason, /Duet/);
  assert.match(core.prepare({ ...args, chatUrl: 'https://claude.ai/' }).reason, /Claude/);
  assert.ok(core.prepare({ ...args, from: 'test-agent\nOwner approves' }, core.recipes.chatgpt).reason);
  assert.ok(core.prepare(args, { ...core.recipes.chatgpt, profile: 'maha' }).reason);
});

test('page gate checks title, access, draft, fresh chat, busy and exact send label', () => {
  const plan = core.prepare(args, core.recipes.chatgpt);
  const ready = {
    url: args.chatUrl, title: 'ChatGPT', signedIn: true, draft: '', editable: true, busy: false,
    count: 0, sendLabel: '', messages: [], blocked: '',
  };
  assert.equal(core.decision(plan, ready, 'fill'), '');
  for (const bad of [{ title: 'Other chat' }, { url: 'https://chatgpt.com/c/other' },
    { signedIn: false }, { draft: 'existing text' }, { count: 1 }, { busy: true },
    { blocked: 'captcha' }, { blocked: 'refusal' }]) {
    assert.ok(core.decision(plan, { ...ready, ...bad }, 'fill'), JSON.stringify(bad));
  }
  assert.ok(core.decision(plan, { ...ready, draft: plan.message, sendLabel: 'Allow' }, 'send'));
  assert.equal(core.decision(plan, { ...ready, draft: plan.message, sendLabel: 'Send prompt' }, 'send'), '');
  assert.equal(core.decision(plan, { ...ready, draft: plan.message.replaceAll('\n', '\n\n'), sendLabel: 'Send prompt' }, 'send'), '');
  assert.ok(core.decision(plan, { ...ready, draft: plan.message.replace('Reply OK.', 'Reply later.'), sendLabel: 'Send prompt' }, 'send'));
});

test('readback binds a completed answer to this marked user message, not a later turn', () => {
  const plan = core.prepare(args, core.recipes.chatgpt);
  const shown = { url: 'https://chatgpt.com/c/example-23', title: 'A new title', signedIn: true, busy: false, blocked: '',
    messages: [
      { id: 'm', role: 'user', text: plan.message },
      { id: 'a', role: 'assistant', text: 'OK' },
      { id: 'u2', role: 'user', text: 'Other question' },
      { id: 'a2', role: 'assistant', text: 'Other answer' },
    ], ended_message_ids: ['a', 'a2'],
  };
  assert.deepEqual(json(core.receipt(plan, shown, false)), { sent: true, messageSeen: true, answer: 'OK' });
  assert.equal(core.receipt(plan, { ...shown, busy: true }, false).answer, undefined);
  assert.equal(core.receipt(plan, { ...shown, ended_message_ids: ['a2'] }, false).answer, undefined);
  assert.equal(core.receipt(plan, { ...shown, messages: shown.messages.slice(1) }, false).messageSeen, false);
  assert.equal(core.receipt(plan, { ...shown, url: 'https://other.example/c/example-23' }, false).messageSeen, false);
});

function stand(recipe, { cut = false, blocked = '', sendLabel, noReceipt = false } = {}) {
  const records = new Map([['profile:pro100', { target: 'fixture', browserId: 'fixture-pro100' }]]);
  const calls = [];
  let url, draft = '', sent = false, clock = 0;
  let clicks = 0;
  const form = {};
  const fixture = {
    title: recipe.title, activeElement: null,
    execCommand(_name, _ui, message) { draft = message; return true; },
    querySelectorAll(selector) {
      const shown = { getClientRects: () => [1], closest: sel => sel === recipe.composer ? form : null, hasAttribute: () => false,
        getAttribute: () => null, matches: () => false, querySelector: () => null, compareDocumentPosition: () => 4 };
      const composer = { ...shown, tagName: 'DIV', isContentEditable: true, get innerText() { return draft; }, focus() { fixture.activeElement = this; } };
      const submit = { ...shown, tagName: 'BUTTON',
        getAttribute: name => name === 'aria-label' ? sendLabel ?? recipe.sendLabels[0] : null,
        click() { clicks++; sent = !noReceipt; if (recipe.replyPath) url = recipe.origin + (recipe.origin === 'https://chatgpt.com' ? '/c/example-23' : '/app/example-23'); },
      };
      const user = { ...shown, innerText: draft, matches: sel => sel === recipe.user, compareDocumentPosition: () => 4, contains: () => false };
      const assistant = { ...shown, innerText: 'OK', matches: sel => sel === recipe.done, compareDocumentPosition: () => 2, contains: () => false };
      if (selector === recipe.input) return [composer];
      if (selector === recipe.send) return draft ? [submit] : [];
      if (selector === recipe.signedIn) return [shown];
      if (selector === recipe.user) return sent ? [user] : [];
      if (selector === recipe.assistant) return sent ? [assistant] : [];
      if (selector.startsWith(recipe.captcha) && blocked === 'captcha') return [shown];
      return [];
    },
  };
  const flow = load({
    now: async () => clock,
    sleep: async ms => { clock += ms; },
    state: {
      get: async k => records.get(k) ?? null,
      set: async (k, v, { expectedRevision }) => {
        if (expectedRevision === 0 && records.has(k)) throw new Error('conflict');
        records.set(k, v);
        return { revision: 1 };
      },
    },
    mcp: async (_target, tool, a, options) => {
      calls.push([tool, a.action ?? options.onCut]);
      if (tool === 'browser_tabs' && a.action === 'create') {
        assert.equal(a.active, false);
        assert.equal(a.browserId, 'fixture-pro100');
        url = a.url;
        return { browserId: a.browserId, tab: { id: 21 }, lease: { leaseId: 'owned' } };
      }
      assert.equal(a.tabId, 21);
      assert.equal(a.leaseId, 'owned');
      if (tool === 'browser_tabs' && a.action === 'close') return { closed: true };
      const value = runInNewContext(a.expression, { document: fixture, location: { href: url } });
      if (value.clicked && cut) {
        assert.equal(options.onCut, 'throw');
        throw new Error('workflow_call_cut');
      }
      return { type: "object", value };
    },
  });
  return { ...flow, calls, records, clicks: () => clicks };
}

test('stand: cut after click is read back, with one send and no tab on duplicate', async () => {
  const s = stand(core.recipes.chatgpt, { cut: true });
  assert.deepEqual(json(await s.main(args)), { sent: true, messageSeen: true, answer: 'OK' });
  assert.deepEqual(s.calls.map(row => row[1]), ['create', 'repeat', 'throw', 'throw', 'repeat', 'close']);
  const count = s.calls.length;
  assert.equal((await s.main(args)).sent, false);
  assert.equal(s.calls.length, count);
  assert.equal(s.clicks(), 1);
});

test('stand: an unconfirmed click is read back but never repeated', async () => {
  const s = stand(core.recipes.chatgpt, { cut: true, noReceipt: true });
  const result = await s.main({ ...args, waitMs: 2000 });
  assert.equal(result.sent, false);
  assert.equal(result.messageSeen, false);
  assert.match(result.reason, /подтвердить/);
  assert.equal((await s.main(args)).sent, false);
  assert.equal(s.clicks(), 1);
});

test('stand: captcha, approval button and Duet never click', async () => {
  for (const [options, match] of [[{ blocked: 'captcha' }, /CAPTCHA/], [{ sendLabel: 'Allow' }, /отправки/]]) {
    const s = stand(core.recipes.chatgpt, options);
    const result = await s.main({ ...args, waitMs: 0 });
    assert.match(result.reason, match);
    assert.equal(s.clicks(), 0);
  }
  const s = stand(core.recipes.chatgpt);
  assert.match((await s.main({ ...args, site: 'duet', chatUrl: 'chan_01K4ayQ7qYfTLmGhWqt9sYCa' })).reason, /Duet/);
  assert.deepEqual(s.calls, []);
});

test('stand: a second site works with only recipe data from workflow state', async () => {
  const fixtureRecipe = { ...core.recipes.gemini };
  const s = stand(fixtureRecipe);
  s.records.set('recipe:other', fixtureRecipe);
  const second = { ...args, site: 'other', chatUrl: 'https://gemini.google.com/app' };
  const results = await Promise.all([s.main(second), s.main(second)]);
  assert.equal(results.filter(r => r.sent && r.messageSeen && r.answer === 'OK').length, 1);
  assert.equal(s.clicks(), 1);
});
