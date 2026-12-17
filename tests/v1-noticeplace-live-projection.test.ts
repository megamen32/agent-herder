import { describe, expect, it } from 'vitest';
import { classifyNoticePlaceExecution, noticePlaceSnapshot } from '../src/automation/v1-noticeplace-runtime.js';

// Exact live evidence for operation np-qa-terminal-proof-20261217-f2339568-03,
// captured read-only on 2026-12-17 from the production OpenCode v2.5.1 server
// (127.0.0.1:4095), projected by the deployed central Rust pass-through
// (proof: crates/herder/src/adapters/opencode/read/live_payload_scratch_tests.rs).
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
  it('cannot classify at all: noticePlaceSnapshot rejects the live row without native.model (degrades to unknown)', () => {
    // The deployed executionRead catches this throw and degrades silently to bare unknown,
    // which is exactly the observed GET response: admitted, execution_state unknown, no execution_evidence.
    expect(() => noticePlaceSnapshot(LIVE_SESSION_ROW, LIVE_MESSAGES))
      .toThrow(/rust_authoritative_snapshot_contract_unavailable/);
  });

  it('returns succeeded when the two fields are supplied (Lead in-memory hypothesis reproduced)', () => {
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
    expect(verdict.execution_state).toBe('succeeded');
    expect((verdict as { result?: { text?: string } }).result?.text).toContain('NP_TERMINAL_PROOF_OK');
    expect((verdict as { execution_evidence?: Record<string, unknown> }).execution_evidence).toEqual({
      user_message_id: RECEIPT,
      assistant_message_id: 'msg_28168a9e2001d4lmdlK4q9jfos',
      revision: snapshot.revision,
      source: 'rust-session-messages',
    });
  });

  it('never infers success from completion or order alone (linkage required even with model)', () => {
    const noModel = { ...LIVE_SESSION_ROW, native: { ...LIVE_SESSION_ROW.native, model: 'minimax-coding-plan/MiniMax-M3.1-Flash' } };
    // Model present but linkage absent: UNKNOWN, not succeeded.
    expect(classifyNoticePlaceExecution(noticePlaceSnapshot(noModel, LIVE_MESSAGES), RECEIPT).execution_state).toBe('unknown');
    expect(() => noticePlaceSnapshot({ ...LIVE_SESSION_ROW, native: { ...LIVE_SESSION_ROW.native, model: null } }, LIVE_MESSAGES)).toThrow(/rust_authoritative_snapshot_contract_unavailable/);
  });
});
