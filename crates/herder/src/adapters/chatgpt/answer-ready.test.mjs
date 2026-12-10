import {readFileSync} from 'node:fs';
import {runInNewContext} from 'node:vm';
import {test} from 'node:test';
import assert from 'node:assert/strict';

const source = readFileSync(new URL('./answer-ready.js', import.meta.url), 'utf8');

test('emits once for an observed completed turn, never for a loaded old answer', () => {
  let busy = false;
  let callback;
  let timers = [];
  const flush = () => { const pending = timers; timers = []; pending.forEach(fn => fn()); };
  const events = [];
  let messageId = 'old-answer';
  const message = {getAttribute: () => messageId};
  const document = {documentElement: {}, querySelectorAll: selector =>
    selector === 'button' ? (busy ? [{getAttribute: name => name === 'data-testid' ? 'stop-button' : null}] : []) : [message]};
  runInNewContext(source, {document, location: {pathname: '/c/conversation-1'},
    MutationObserver: class { constructor(cb) { callback = cb; } observe() {} },
    bezbrowser: {emit: (...args) => events.push(args)}, Date,
    setTimeout: fn => { timers.push(fn); return fn; },
    clearTimeout: fn => { timers = timers.filter(timer => timer !== fn); }});
  callback();
  assert.equal(events.length, 0);
  busy = true;
  callback();
  messageId = 'assistant-1';
  busy = false;
  callback();
  busy = true;
  callback();
  flush();
  assert.equal(events.length, 0, 'a transient disappearance is not completion');
  busy = false;
  callback();
  flush();
  callback();
  assert.equal(events.length, 1);
  assert.equal(events[0][0], 'answer-ready');
  assert.equal(events[0][1].conversationId, 'conversation-1');
  assert.equal(events[0][1].messageId, 'assistant-1');
});
