import { describe, expect, it } from 'vitest';
import { groupSessionMessages, joinAssistantTurnMessages } from '../src/web-ui/message-groups.js';
import type { SessionMessageView } from '../src/types/index.js';
import { normalizeSessionMessages } from '../src/web-ui/session-message-normalize.js';

describe('session messages from history readers', () => {
  it('preserves text-only messages and existing structured parts for rendering', () => {
    const messages = [
      { id: '1', role: 'assistant' as const, turnId: 'turn', text: 'hello' },
      { id: '2', role: 'assistant' as const, turnId: 'turn', text: '', parts: [{ type: 'text' as const, text: 'answer' }] },
    ];
    const groups = groupSessionMessages(normalizeSessionMessages(messages));
    const joined = joinAssistantTurnMessages(groups[0].messages);
    expect(joined[0].parts).toEqual([{ type: 'text', text: 'hello' }, { type: 'text', text: 'answer' }]);
  });

  it('says why a turn without an answer failed instead of showing nothing', () => {
    const text = (terminal_failure?: SessionMessageView['terminal_failure'], text = '') =>
      normalizeSessionMessages([{ id: '1', role: 'assistant' as const, text, terminal_failure }])[0].text;
    expect(text({ cause: 'no_answer', httpStatus: null })).toBe('⚠️ Ответа нет: программа приняла сообщение, но не начала ход. Проверьте, доступна ли ей эта модель.');
    expect(text({ cause: 'auth', httpStatus: 401 })).toBe('⚠️ Ответа нет: провайдер не принимает вход или ключ (HTTP 401).');
    expect(text({ cause: 'something new', httpStatus: null })).toBe('⚠️ Ответа нет: провайдер ответил ошибкой.');
    expect(text({ cause: 'other', httpStatus: null, interrupted: true })).toBe('⚠️ Ответа нет: ход прерван.');
    expect(text({ cause: 'auth', httpStatus: 401 }, 'partial')).toBe('partial');
    expect(text(undefined)).toBe('');
  });
});
