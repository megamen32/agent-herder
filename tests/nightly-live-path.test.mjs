import test from 'node:test';
import assert from 'node:assert/strict';
import main, { afterRead, answerAfter, classify, letter, receiptId, runRecorded, walk } from '../crates/herder/workflows/nightly-live-path.ts';

const good = [
  { step: 'create', atMs: 1, status: 'ok', messageId: 'prompt-1' },
  { step: 'first_answer', atMs: 2, status: 'ok', messageId: 'answer-1' },
  { step: 'second_send', atMs: 3, status: 'ok', messageId: 'prompt-2' },
  { step: 'second_answer', atMs: 4, status: 'ok', messageId: 'answer-2' },
  { step: 'transcript', atMs: 5, status: 'ok', messageIds: ['prompt-1', 'answer-1', 'prompt-2', 'answer-2'] },
  { step: 'archive', atMs: 6, status: 'ok' },
];
const replace = (i, update) => good.map((row, index) => index === i ? { ...row, ...update } : row);
const fault = (step, code, atMs) => ({ kind: 'fault', step, code, atMs });
for (const [name, observations, expected] of [
  ['complete ordered record', good, { kind: 'ok' }],
  ['first answer missing', replace(1, { status: 'missing' }).slice(0, 2), fault('first_answer', 'no_first_answer', 2)],
  ['answer lost from transcript', replace(4, { messageIds: ['prompt-1', 'prompt-2', 'answer-2'] }), fault('transcript', 'answer_lost', 5)],
  ['transcript out of order', replace(4, { messageIds: ['prompt-1', 'prompt-2', 'answer-1', 'answer-2'] }), fault('transcript', 'order_wrong', 5)],
  ['step refused', replace(2, { status: 'refused', code: 'fixture_refused' }).slice(0, 3), fault('second_send', 'fixture_refused', 3)],
  ['unknown send is terminal', replace(2, { status: 'unknown', code: 'send_outcome_unknown' }), fault('second_send', 'send_outcome_unknown', 3)],
  ['empty record is not success', [], fault('create', 'missing_step', 0)],
  ['cut record before transcript is not success', good.slice(0, 4), fault('transcript', 'missing_step', 4)],
  ['archive refusal', replace(5, { status: 'refused', code: 'archive_refused' }), fault('archive', 'archive_refused', 6)],
]) test(name, () => assert.deepEqual(classify(observations), expected));

async function sample(rows) {
  const calls = [];
  const mcp = async step => {
    calls.push(step);
    const row = rows[calls.length - 1];
    assert.ok(row, 'unexpected synthetic action');
    assert.equal(step, row.step);
    return row;
  };
  return { result: await runRecorded(mcp), calls };
}
test('synthetic good night visits all six steps once', async () => {
  const { result, calls } = await sample(good);
  assert.deepEqual(result, { kind: 'ok' });
  assert.deepEqual(calls, good.map(row => row.step));
});
test('synthetic missing first answer stops before a second send', async () => {
  const { result, calls } = await sample(replace(1, { status: 'missing' }));
  assert.deepEqual(result, fault('first_answer', 'no_first_answer', 2));
  assert.deepEqual(calls, ['create', 'first_answer']);
});
test('synthetic unknown second send is not repeated and stops', async () => {
  const { result, calls } = await sample(replace(2, { status: 'unknown', code: 'send_outcome_unknown' }));
  assert.deepEqual(result, fault('second_send', 'send_outcome_unknown', 3));
  assert.deepEqual(calls, ['create', 'first_answer', 'second_send']);
});

// The answers of herder below keep the shape seen on server-100 on 2026-12-27.
const receipt = id => ({ outcome: 'confirmed', native_receipt_id: `ahap-receipt:v1:{"kind":"message","native_id":"${id}"}` });
const row = (id, role) => ({ id, role, text: id });

function fakeHerder({ on = {} } = {}) {
  const calls = [], rows = [], ended = [];
  const reply = (promptId, answerId) => { rows.push(row(promptId, 'user'), row(answerId, 'assistant')); ended.push(answerId); };
  const tools = {
    session_create: () => { reply('p1', 'a1'); return { create: { session_ref: 'session:1' }, prompt: receipt('p1') }; },
    deliver_message: () => { reply('p2', 'a2'); return receipt('p2'); },
    session_messages: () => ({ page: { messages: rows, ended_message_ids: ended } }),
    session_archive: () => ({ archived: true }),
    ...on,
  };
  const world = {
    call: async (tool, args) => { calls.push([tool, args]); return tools[tool](args); },
    now: async () => calls.length,
    sleep: async () => {},
  };
  const count = tool => calls.filter(([name]) => name === tool).length;
  return { world, calls, count };
}

test('a good night opens one chat, sends twice and archives it', async () => {
  const herder = fakeHerder();
  const { check, session } = await walk(herder.world, 'account', 'n1');
  assert.deepEqual(check, { kind: 'ok' });
  assert.equal(session, 'session:1');
  assert.deepEqual(['session_create', 'deliver_message', 'session_archive'].map(herder.count), [1, 1, 1]);
  const keys = herder.calls.map(([, args]) => args.request_key).filter(Boolean);
  assert.deepEqual(keys, ['create', 'second_send', 'archive'].map(step => `nightly-live-path:n1:${step}`));
  assert.equal(letter(check, 'account', 'n1', session), null);
});
test('a cron tick runs the nightly path on the account saved in workflow state', async () => {
  const herder = fakeHerder();
  const globals = {
    state: { get: async key => key === 'account' ? 'saved-account' : undefined },
    now: herder.world.now,
    sleep: herder.world.sleep,
    mcp: async (_target, tool, args) => herder.world.call(tool, args),
  };
  Object.assign(globalThis, globals);
  try {
    const result = await main({ source: 'cron', event: 'schedule', payload: { scheduled_at_ms: 0 } });
    assert.deepEqual(result.check, { kind: 'ok' });
    assert.equal(herder.calls[0][1].instance_ref, 'saved-account');
  } finally {
    for (const key of Object.keys(globals)) delete globalThis[key];
  }
});
test('a lost reply to a send is reported and never sent again', async () => {
  const herder = fakeHerder({ on: { deliver_message: () => { throw new Error('gptadmin_deadline'); } } });
  const { check, session } = await walk(herder.world, 'account', 'n1');
  assert.deepEqual([check.kind, check.step, check.code], ['fault', 'second_send', 'gptadmin_deadline']);
  assert.deepEqual(['deliver_message', 'session_archive'].map(herder.count), [1, 0]);
  assert.match(letter(check, 'account', 'n1', session), /second_send: gptadmin_deadline.*session:1/s);
});
test('an answer that never ends is a missing first answer', async () => {
  const herder = fakeHerder({ on: { session_messages: () => ({ page: { messages: [row('p1', 'user'), row('a1', 'assistant')], ended_message_ids: [] } }) } });
  const { check } = await walk(herder.world, 'account', 'n1');
  assert.deepEqual([check.step, check.code], ['first_answer', 'no_first_answer']);
  assert.equal(herder.count('deliver_message'), 0);
});
test('one failed read does not fail the night', async () => {
  let reads = 0;
  const good = fakeHerder();
  const { call } = good.world;
  good.world.call = async (tool, args) => {
    if (tool === 'session_messages' && reads++ === 0) throw new Error('Bad Gateway');
    return call(tool, args);
  };
  assert.deepEqual((await walk(good.world, 'account', 'n1')).check, { kind: 'ok' });
});
test('a chat without a confirmed prompt is unknown, not good', async () => {
  const herder = fakeHerder({ on: { session_create: () => ({ create: { session_ref: 'session:1' }, prompt: { outcome: 'unknown' } }) } });
  const { check } = await walk(herder.world, 'account', 'n1');
  assert.deepEqual([check.step, check.code], ['create', 'send_outcome_unknown']);
});
test('receipts and answers are read by id', () => {
  assert.equal(receiptId(receipt('x')), 'x');
  assert.equal(receiptId({ outcome: 'confirmed', native_receipt_id: 'ahap-receipt:v1:{broken' }), undefined);
  const read = { page: { messages: [row('a0', 'assistant'), row('p1', 'user'), row('a1', 'assistant')], ended_message_ids: ['a0', 'a1'] } };
  assert.equal(answerAfter(read, 'p1'), 'a1');
  assert.equal(answerAfter(read, 'other'), undefined);
});
test('an awaited answer: accept it, read again, or name the last fault', () => {
  for (const [left, read, expected] of [
    [3, { answer: 'a1' }, { move: 'done', seen: { status: 'ok', messageId: 'a1' } }],
    [3, { answer: undefined }, { move: 'again', next: { left: 2 } }],
    [3, { error: 'x' }, { move: 'again', next: { left: 2 } }],
    [1, { answer: undefined }, { move: 'done', seen: { status: 'missing' } }],
    [1, { error: 'x' }, { move: 'done', seen: { status: 'refused', code: 'x' } }],
  ]) assert.deepEqual(afterRead({ left }, read), expected);
});
