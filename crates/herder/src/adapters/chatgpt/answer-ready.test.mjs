// VM wiring tests; timers and the DOM edge are local fakes, not pure policy.
import {readFileSync} from 'node:fs';
import {createContext, runInContext} from 'node:vm';
import {test} from 'node:test';
import assert from 'node:assert/strict';


// The selectors of the page are put into the scripts by Rust (`dom_selectors.rs`); the tests read them from the same place.
const fillSelectors = source => {
  const rust = readFileSync(new URL('./dom_selectors.rs', import.meta.url), 'utf8');
  const get = name => JSON.parse('"' + rust.match(new RegExp('const ' + name + ': &str = "(.*)";'))[1] + '"');
  return source.replace(/__(ASSISTANT_TURN|USER_TURN|ID_HOLDER)__/g, (_, key) => get(key));
};
const source = fillSelectors(readFileSync(new URL('./answer-ready.js', import.meta.url), 'utf8'));

function fixture() {
  let now = 0;
  let busy = false;
  let messageId = 'old-answer';
  let callback;
  let connected = 0;
  let domReads = 0;
  let timerId = 0;
  const timers = new Map();
  const listeners = new Map();
  const context = {
    location: {origin: 'https://chatgpt.com', pathname: '/c/c1'},
    performance: {timeOrigin: 10000, now: () => now},
    Date: {now: () => 20000 + now},
    document: {documentElement: {}, querySelectorAll: selector => {
      domReads++;
      return selector === 'button'
        ? (busy ? [{getAttribute: name => name === 'data-testid' ? 'stop-button' : null}] : [])
        : (messageId ? [{getAttribute: () => messageId}] : []);
    }},
    MutationObserver: class {
      constructor(cb) { callback = cb; }
      observe() { connected++; }
      disconnect() { connected--; }
    },
    setTimeout: (fn, delay) => { const id = ++timerId; timers.set(id, {at: now + delay, fn}); return id; },
    clearTimeout: id => timers.delete(id),
    addEventListener: (name, fn) => listeners.set(name, fn),
    removeEventListener: name => listeners.delete(name),
  };
  createContext(context);
  const api = runInContext(source, context);
  // VM global symbol writes do not appear on the host's sandbox object.
  const getSlot = () => runInContext(
    "globalThis[Symbol.for('agent-herder.chatgpt.answer-ready')]", context);
  const setSlot = value => {
    context.slotValue = value;
    runInContext("globalThis[Symbol.for('agent-herder.chatgpt.answer-ready')] = slotValue", context);
    delete context.slotValue;
  };
  assert.equal(typeof api?.observe, 'function');
  const options = {owner: 'owned-observer', conversationId: 'c1', documentId: '10000', deadlineMs: 12000, state: null};
  return {
    api, context, options, getSlot, setSlot,
    reads: () => domReads,
    observe: overrides => api.observe({...options, ...overrides}),
    set: (nextBusy, nextMessage = messageId) => { busy = nextBusy; messageId = nextMessage; callback(); },
    advance: async value => {
      now = value;
      for (;;) {
        const due = [...timers.entries()].filter(([, timer]) => timer.at <= now).sort((a, b) => a[1].at - b[1].at)[0];
        if (!due) break;
        timers.delete(due[0]); due[1].fn(); await Promise.resolve();
      }
    },
    clean: () => { assert.equal(connected, 0); assert.equal(timers.size, 0); assert.equal(listeners.size, 0); assert.equal(getSlot(), undefined); },
  };
}

test('owned observer emits only an observed completion and disconnects before its receipt', async () => {
  const f = fixture();
  const waiting = f.observe();
  f.set(false); f.set(true); f.set(false, 'assistant-1');
  await f.advance(499);
  assert.ok(f.getSlot(), 'debounce is still pending');
  await f.advance(500);
  const result = await waiting;
  assert.equal(result.cleaned, true);
  assert.equal(result.events.length, 1);
  assert.deepEqual(JSON.parse(JSON.stringify(result.events[0].data)),
    {conversationId: 'c1', messageId: 'assistant-1', ts: 20500});
  f.clean();
});

test('a transient busy disappearance cannot finish the owned wait', async () => {
  const f = fixture();
  const waiting = f.observe();
  f.set(true); f.set(false, 'assistant-1'); f.set(true);
  await f.advance(500);
  assert.ok(f.getSlot());
  f.set(false);
  await f.advance(1000);
  assert.equal((await waiting).events.length, 1);
  f.clean();
});

test('an absolute deadline disconnects an idle old-answer observer', async () => {
  const f = fixture();
  const waiting = f.observe();
  await f.advance(2000);
  const result = await waiting;
  assert.equal(result.events.length, 0);
  assert.equal(result.cleaned, true);
  f.clean();
});

test('foreign stop tokens cannot remove an owned observer', async () => {
  const f = fixture();
  const waiting = f.observe();
  assert.equal(f.api.stop({...f.options, owner: 'foreign'}).stopped, false);
  assert.ok(f.getSlot());
  assert.equal(f.api.stop(f.options).stopped, true);
  assert.equal((await waiting).cleaned, true);
  f.clean();
});

test('a foreign observer slot is preserved without installing another observer', async () => {
  const f = fixture();
  const foreign = {owner: 'someone-else'};
  f.setSlot(foreign);
  const result = await f.observe();
  assert.equal(result.available, false);
  assert.equal(f.getSlot(), foreign);
  f.setSlot(undefined);
  f.clean();
});

test('navigation stops observation before reading another conversation', async () => {
  const f = fixture();
  const waiting = f.observe();
  f.set(true);
  const reads = f.reads();
  f.context.location.pathname = '/c/other';
  f.set(false, 'foreign-message');
  const result = await waiting;
  assert.equal(result.available, false);
  assert.equal(result.events.length, 0);
  assert.equal(f.reads(), reads, 'no DOM reads from the other conversation');
  f.clean();
});

test('late admission after the absolute deadline creates no observer', async () => {
  const f = fixture();
  await f.advance(2000);
  const result = await f.observe();
  assert.equal(result.cleaned, true);
  assert.equal(result.events.length, 0);
  assert.equal(f.api.inspect(f.options).settled, true);
  f.clean();
});

test('expiry cannot certify cleanup of a replaced foreign slot', async () => {
  const f = fixture();
  const foreign = {owner: 'someone-else'};
  f.setSlot(foreign);
  await f.advance(2000);
  assert.equal(f.api.stop(f.options).stopped, false);
  assert.equal(f.api.inspect(f.options).settled, false);
  assert.equal(f.getSlot(), foreign);
  f.setSlot(undefined);
  f.clean();
});

test('the observer looks for the assistant turn of the new markup as well as of the old one', () => {
  assert.ok(source.includes('data-chatgpt-assistant-response'), 'the new markup');
  assert.ok(source.includes('data-message-author-role="assistant"'), 'the old markup');
  assert.ok(!source.includes('__ASSISTANT_TURN__'), 'no placeholder is left');
});
