import type { SessionMessageView } from '../types/index.js';

const REASONS: Record<string, string> = {
  no_answer: 'программа приняла сообщение, но не начала ход. Проверьте, доступна ли ей эта модель',
  auth: 'провайдер не принимает вход или ключ',
  quota_exhausted: 'лимит аккаунта исчерпан',
  model_capacity: 'модель перегружена',
  model_unavailable: 'модель недоступна',
  provider_unreachable: 'провайдер недоступен',
};

/** A failed turn often has no text of its own; without a reason the chat would look silent. */
export function failureText(failure: SessionMessageView['terminal_failure']): string {
  if (!failure) return '';
  const reason = failure.interrupted ? 'ход прерван' : REASONS[failure.cause ?? ''] ?? 'провайдер ответил ошибкой';
  return `⚠️ Ответа нет: ${reason}${failure.httpStatus ? ` (HTTP ${failure.httpStatus})` : ''}.`;
}

/** History adapters may return text-only messages without structured parts. */
export function normalizeSessionMessages(messages: readonly (Omit<SessionMessageView, 'parts'> & { parts?: SessionMessageView['parts'] })[]): SessionMessageView[] {
  return messages.map(message => ({
    ...message,
    text: message.text || failureText(message.terminal_failure),
    parts: Array.isArray(message.parts) ? message.parts : [],
  }));
}
