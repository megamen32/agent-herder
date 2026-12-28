// Pure policy: no browser, DOM, fake clock, timer, network or model.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import {runInNewContext} from 'node:vm';


// The selectors of the page are put into the scripts by Rust (`dom_selectors.rs`); the tests read them from the same place.
const fillSelectors = source => {
  const rust = readFileSync(new URL('./dom_selectors.rs', import.meta.url), 'utf8');
  const get = name => JSON.parse('"' + rust.match(new RegExp('const ' + name + ': &str = "(.*)";'))[1] + '"');
  return source.replace(/__(ASSISTANT_TURN|USER_TURN|ID_HOLDER)__/g, (_, key) => get(key));
};
const source = fillSelectors(readFileSync(new URL('answer-ready.js', import.meta.url), 'utf8'));
const api = runInNewContext(source, Object.create(null));
const empty = {documentId: null, conversationId: null, wasBusy: false, due: null, emitted: [], seq: 0};
const known = {...empty, documentId: 1, conversationId: 'c1'};
const busy = {...known, wasBusy: true};
const pending = {...known, due: 600};
const facts = {owned: true, documentId: 1, target: 'c1', route: 'c1', busy: false,
  messageId: 'm1', nowMs: 100, wallMs: 1000, deadlineMs: 2000};
const action = (kind, extra = {}) => ({kind, ...extra});

for (const [name, state, observed, expectedAction, expectedState] of [
  ['loaded old answer', empty, {}, action('idle'), known],
  ['observe busy', known, {busy: true}, action('idle'), busy],
  ['busy to idle', busy, {}, action('schedule', {at: 600}), pending],
  ['debounce before boundary', pending, {nowMs: 599}, action('schedule', {at: 600}), pending],
  ['emit at boundary', pending, {nowMs: 600}, action('emit', {conversationId: 'c1', messageId: 'm1', seq: 1, ts: 1000}),
    {...known, emitted: ['c1:m1'], seq: 1}],
  ['busy again cancels debounce', pending, {busy: true, nowMs: 500}, action('idle'), busy],
  ['missing message at boundary', pending, {nowMs: 600, messageId: null}, action('idle'), known],
  ['duplicate completion', {...pending, emitted: ['c1:m1'], seq: 1}, {nowMs: 600}, action('idle'),
    {...known, emitted: ['c1:m1'], seq: 1}],
  ['new completion after duplicate', {...pending, emitted: ['c1:m1'], seq: 1}, {nowMs: 600, messageId: 'm2'},
    action('emit', {conversationId: 'c1', messageId: 'm2', seq: 2, ts: 1000}),
    {...known, emitted: ['c1:m1', 'c1:m2'], seq: 2}],
  ['reload cannot complete an old busy witness', busy, {documentId: 2}, action('idle'), {...known, documentId: 2}],
  ['navigation away', pending, {route: 'other'}, action('stop', {reason: 'route_changed'}), pending],
  ['missing route', pending, {route: null}, action('stop', {reason: 'route_changed'}), pending],
  ['lost observer ownership', pending, {owned: false}, action('stop', {reason: 'observer_replaced'}), pending],
  ['invalid clock observation', pending, {nowMs: NaN}, action('stop', {reason: 'invalid_clock'}), pending],
  ['absolute deadline', pending, {nowMs: 2000}, action('stop', {reason: 'deadline'}), pending],
  ['expired observation never emits', pending, {nowMs: 2500}, action('stop', {reason: 'deadline'}), pending],
]) {
  test('answer-ready decision: ' + name, () => {
    assert.equal(typeof api?.decide, 'function');
    const frozenState = Object.freeze({...state, emitted: Object.freeze([...state.emitted])});
    const actual = api.decide(frozenState, Object.freeze({...facts, ...observed}));
    assert.deepEqual(JSON.parse(JSON.stringify(actual)), {state: expectedState, action: expectedAction});
  });
}
