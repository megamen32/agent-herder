import { describe, expect, it } from 'vitest';
import { classifyNoticePlaceExecution, noticePlaceSnapshot } from '../src/automation/v1-noticeplace-runtime.js';

// Exact live evidence for operation np-qa-terminal-proof-20261217-f2339568-03,
// captured read-only on 2026-12-17 from the production OpenCode v2.5.1 server
// (127.0.0.1:4095), projected by the deployed central Rust pass-through
// (proof: crates/herder/src/adapters/opencode/read/live_payload_contract_tests.rs).
// The live payloads carry no session model and no assistant parentID; the
// classifier may only correlate through the dedicated-session cardinality
// invariant with the durable attempt's created flag (fail closed otherwise).
const LIVE_SESSION_ROW = {
  id: 'ses_d7e975706ffetqpb6G4f6umJiO',
  title: 'Terminal lookup QA',
  status: 'idle',
  model: null,
  session_ref: 'session:50ea2cfa92ffb88f1560d20a1683f539',
  address: { instance: { instance_id: 'opencode-noticeplace-local', node: 'roomhacker-server-100' }, native_session_id: 'ses_d7e975706ffetqpb6G4f6umJiO' },
  native: { harness: 'opencode', cwd: '/home/roomhacker/agents-projects/agent-herder', status: 'idle' },
  human_stop: { held: false },
};
const LIVE_MESSAGES = {
  session_ref: 'session:50ea2cfa92ffb88f1560d20a1683f539',
  page: {
    messages: [
      { id: 'msg_28168a995001C1dJQGYJ2i8j8h', role: 'user', text: 'NoticePlace terminal-lookup QA (bounded, harmless): reply with the single marker NP_TERMINAL_PROOF_OK and stop. Do not modify anything.', created: 1797467449800, completed: null, partial: null },
      { id: 'msg_28168a9e2001d4lmdlK4q9jfos', parent_id: null, role: 'assistant', text: 'NP_TERMINAL_PROOF_OK', created: 1797467449856, completed: 1797467452580, partial: false, phase: 'stop' },
    ],
    next_cursor: null,
    complete: true,
  },
};
const RECEIPT = 'msg_28168a995001C1dJQGYJ2i8j8h';

describe('deployed classifier against exact live native evidence', () => {
  it('keeps the snapshot authoritative with an absent session model (identity, cwd, status and stop stay strict)', () => {
    const snapshot = noticePlaceSnapshot(LIVE_SESSION_ROW, LIVE_MESSAGES);
    expect(snapshot).toMatchObject({ nativeSessionId: 'ses_d7e975706ffetqpb6G4f6umJiO', cwd: '/home/roomhacker/agents-projects/agent-herder', status: 'idle', humanStopHeld: false });
    expect(snapshot.model).toBeUndefined();
  });

  it('classifies the preserved real operation succeeded with NP_TERMINAL_PROOF_OK through dedicated-session cardinality', () => {
    const snapshot = noticePlaceSnapshot(LIVE_SESSION_ROW, LIVE_MESSAGES);
    const verdict = classifyNoticePlaceExecution(snapshot, RECEIPT, true);
    expect(verdict).toMatchObject({ execution_state: 'succeeded', result: { text: 'NP_TERMINAL_PROOF_OK' }, execution_evidence: { user_message_id: RECEIPT, assistant_message_id: 'msg_28168a9e2001d4lmdlK4q9jfos', source: 'rust-session-messages' } });
  });

  it('stays UNKNOWN for the same live evidence without the durable created flag', () => {
    const snapshot = noticePlaceSnapshot(LIVE_SESSION_ROW, LIVE_MESSAGES);
    expect(classifyNoticePlaceExecution(snapshot, RECEIPT).execution_state).toBe('unknown');
    expect(classifyNoticePlaceExecution(snapshot, RECEIPT, false).execution_state).toBe('unknown');
  });

  it('still succeeds on the explicit parent_id path when the payload carries the linkage', () => {
    const supplied = {
      ...LIVE_SESSION_ROW,
      native: { ...LIVE_SESSION_ROW.native, model: 'minimax-coding-plan/MiniMax-M3.1-Flash' },
    };
    const suppliedMessages = {
      ...LIVE_MESSAGES,
      page: {
        ...LIVE_MESSAGES.page,
        messages: LIVE_MESSAGES.page.messages.map((row) => row.role === 'assistant' ? { ...row, parent_id: RECEIPT } : row),
      },
    };
    const snapshot = noticePlaceSnapshot(supplied, suppliedMessages);
    const verdict = classifyNoticePlaceExecution(snapshot, RECEIPT);
    expect(verdict).toMatchObject({ execution_state: 'succeeded', result: { text: 'NP_TERMINAL_PROOF_OK' }, execution_evidence: { user_message_id: RECEIPT, assistant_message_id: 'msg_28168a9e2001d4lmdlK4q9jfos', source: 'rust-session-messages' } });
  });

  it('never infers success from completion or order alone (linkage or cardinality required)', () => {
    const snapshot = noticePlaceSnapshot({ ...LIVE_SESSION_ROW, native: { ...LIVE_SESSION_ROW.native, model: 'minimax-coding-plan/MiniMax-M3.1-Flash' } }, LIVE_MESSAGES);
    expect(classifyNoticePlaceExecution(snapshot, RECEIPT).execution_state).toBe('unknown');
    const conflicting = { ...LIVE_MESSAGES, page: { ...LIVE_MESSAGES.page, messages: [...LIVE_MESSAGES.page.messages, { id: 'msg_extra', parent_id: null, role: 'assistant', text: 'other', created: 2, completed: 3, partial: false, phase: 'stop' }] } };
    expect(classifyNoticePlaceExecution(noticePlaceSnapshot(LIVE_SESSION_ROW, conflicting), RECEIPT, true).execution_state).toBe('unknown');
    expect(() => noticePlaceSnapshot({ ...LIVE_SESSION_ROW, native: { ...LIVE_SESSION_ROW.native, status: 7 } }, LIVE_MESSAGES)).toThrow(/rust_authoritative_snapshot_contract_unavailable/);
  });
});
