import assert from 'node:assert/strict';
import { test } from 'vitest';
import { readNoticePlaceDiagnosisMessages } from '../src/automation/v1-noticeplace-diagnosis-messages.js';

const admission = { operationId: 'operation:once', inputId: 'input:once', nativeReceiptId: 'ahap-receipt:v1:{"kind":"message","native_id":"msg_initial"}' };
const message = (id, role, created, phase) => ({ id, role, created, ...(phase ? { phase } : {}) });
const result = (messages, cursor = null) => ({ session_ref: 'session:exact', page: { messages, next_cursor: cursor, complete: cursor === null } });

test('orders native newest-first messages and removes everything before the admitted input', async () => {
  const output = await readNoticePlaceDiagnosisMessages({
    sessionRef: 'session:exact', admission,
    initial: result([message('answer', 'assistant', 30, 'stop'), message('msg_initial', 'user', 20), message('old', 'assistant', 10, 'stop')]),
    readPage: async () => { throw new Error('no additional page expected'); },
  });
  assert.deepEqual(output.messages.map(row => row.id), ['msg_initial', 'answer']);
  assert.equal(output.inputId, 'input:once');
});

test('reads an older page for the exact initial receipt without another admission', async () => {
  const cursors = [];
  const output = await readNoticePlaceDiagnosisMessages({
    sessionRef: 'session:exact', admission,
    initial: result([message('answer', 'assistant', 30, 'stop')], 'older'),
    readPage: async cursor => { cursors.push(cursor); return result([message('msg_initial', 'user', 20)]); },
  });
  assert.deepEqual(cursors, ['older']);
  assert.deepEqual(output.messages.map(row => row.id), ['msg_initial', 'answer']);
});
