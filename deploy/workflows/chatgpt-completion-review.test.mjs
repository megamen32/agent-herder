import assert from 'node:assert/strict';
import {test} from 'node:test';
import run from './chatgpt-completion-review.ts';

const thread = name => ({session_ref: `session:${name}`, native_session_id: `chatgpt::${name}`});
const old = thread('original');
const current = thread('successor');
const reviewer = 'session:existing-sol';
const active = (source, turn_id) => ({thread: source, status: 'active', turn_id});
const plan = reviews => run({action: 'plan', reviewer_session_ref: reviewer, reviews});

test('only an explicitly resolved successor is armed once; idle and unresolved rows are excluded', async () => {
  const handoff = {...active(old, 'old-input'), handoff: {resolved: true, thread: current, turn_id: 'new-input'}};
  const unresolved = {...active(thread('maybe'), 'maybe-input'), handoff: {resolved: false, thread: thread('title-match')}};
  const result = await plan([
    handoff, active(current, 'new-input'), unresolved,
    {...active(thread('idle'), 'done-input'), status: 'accepted'},
    {...active(thread('stop'), 'stop-input'), status: 'human_stop'},
    {...active(thread('blocked'), 'blocked-input'), status: 'blocked'},
  ]);
  assert.equal(result.status, 'ready');
  assert.equal(result.calls.length, 1);
  const [wake] = result.calls;
  assert.equal(wake.name, 'wait_register');
  assert.equal(wake.arguments.session_ref, reviewer);
  assert.deepEqual(wake.arguments.kind, {
    kind: 'session', session_ref: current.session_ref, expected_running_turn_id: 'new-input',
  });
  assert.equal(wake.arguments.request_key, 'chatgpt-review-v1:successor:new-input');
  assert.doesNotMatch(wake.arguments.wake_message, /chatgpt::original/);
  assert.deepEqual((await plan([handoff])).calls, result.calls);
});

test('a stopped or conflicting successor cannot be armed through its predecessor', async () => {
  const handoff = {...active(old, 'old-input'), handoff: {resolved: true, thread: current, turn_id: 'new-input'}};
  assert.deepEqual((await plan([handoff, {...active(current, 'new-input'), status: 'human_stop'}])).calls, []);
  assert.deepEqual((await plan([handoff, active(current, 'conflicting-input')])).calls, []);
});

test('only a confirmed same-session wake and incomplete verdict yield one stable reply', async () => {
  const rule = {
    kind: 'session_completion', rule_ref: 'wait-rule:example', status: 'confirmed',
    delivery_status: 'confirmed', session_ref: reviewer, owner: {harness: 'opencode'},
    request_key: 'chatgpt-review-v1:successor:new-input',
    rule: {expected_running_turn_id: 'new-input'},
    dependencies: [{session_ref: current.session_ref, owner: {harness: 'chatgpt', native_session_id: current.native_session_id},
      native_turn_id: 'new-input', captured_status: 'running', completion: {turn_id: 'new-input', status: 'completed'}}],
  };
  const context = {...current, address: {native_session_id: current.native_session_id}, harness: 'chatgpt',
    human_stop: {held: false}, native_turn: {turn_id: 'new-input', status: 'completed'}};
  const prior_receipt = {complete: true, found: false, delivery_mode: 'queue', session_ref: current.session_ref,
    request_key: 'chatgpt-continue-v1:successor:new-input', target: {native_session_id: current.native_session_id}};
  const args = {action: 'continue', reviewer_session_ref: reviewer, rule_ref: rule.rule_ref,
    wait: rule, context, prior_receipt, verdict: 'incomplete', instruction: 'Check the final integration test and show its output.'};
  const result = await run(args);
  assert.deepEqual(result.call, {name: 'deliver_message', arguments: {
    session_ref: current.session_ref, mode: 'queue', request_key: 'chatgpt-continue-v1:successor:new-input',
    message: args.instruction,
  }});
  assert.equal((await run({...args, instruction: 'Check the deployment.'})).call.arguments.request_key,
    result.call.arguments.request_key);
  for (const verdict of ['accepted', 'unclear', 'blocked', 'human_stop']) {
    assert.equal((await run({...args, verdict})).call, undefined);
  }
  assert.equal((await run({...args, wait: {...rule, delivery_status: 'unknown'}})).call, undefined);
  assert.equal((await run({...args, prior_receipt: {...prior_receipt, found: true, state: 'unknown'}})).call, undefined);
  assert.equal((await run({...args, context: {...context, human_stop: {held: true}}})).call, undefined);
  assert.equal((await run({...args, context: {...context, session_ref: old.session_ref}})).call, undefined);
  assert.equal((await run({...args, context: {...context, native_turn: {turn_id: 'newer', status: 'completed'}}})).call, undefined);
});
