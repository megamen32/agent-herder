import test from 'node:test';
import assert from 'node:assert/strict';
import { classify } from '../crates/herder/workflows/nightly-live-path.ts';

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
  ['archive refusal', replace(5, { status: 'refused', code: 'archive_refused' }), fault('archive', 'archive_refused', 6)],
]) test(name, () => assert.deepEqual(classify(observations), expected));
