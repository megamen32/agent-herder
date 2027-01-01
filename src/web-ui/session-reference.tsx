/**
 * Links of alarms and letters name a session by the reference of the herder
 * (`session:<id>`), not by harness and native id. The server knows whose it is.
 */
import * as React from "react";

export type ReferencedSession = Readonly<{ harness: string; id: string; hostId: string }>;
type Read = (path: string) => Promise<ReferencedSession>;

/** The reference in the key of a link; older alarms sent the word `session:` twice. */
export function sessionReference(key: string | undefined): string | undefined {
  const id = key?.match(/^(?:session:)+([^:\x00-\x1f\x7f]+)$/)?.[1];
  return id && id.length <= 512 ? `session:${id}` : undefined;
}

/** What the owner reads when the link does not open. */
export const referenceErrors: readonly [(error: string) => boolean, { reason: string; hint: string }][] = [
  [error => error === "session_reference_unknown", { reason: "Этой сессии в пастухе уже нет",
    hint: "Ссылка из сообщения верная, но запись о сессии удалена. Что делать: найдите чат поиском по словам из сообщения." }],
  [error => error === "session_reference_ambiguous", { reason: "Эта сессия найдена на нескольких машинах",
    hint: "Что делать: выберите нужный чат в списке." }],
  [error => /^session_reference_/.test(error), { reason: "Пастух ещё ищет эту сессию",
    hint: "Одна из машин пока не ответила. Что делать: нажмите «Повторить» через несколько секунд." }],
];

export const sessionReferencePath = (reference: string): string => `/api/session-reference/${encodeURIComponent(reference)}`;

const RETRY_MS = [1_000, 3_000, 6_000] as const;

/** An owner that did not answer yet is asked again; every other failure is final. */
export const referenceRetryMs = (error: string, attempt: number): number | undefined =>
  error === "session_reference_unread" ? RETRY_MS[attempt] : undefined;

/** Opens the session that the link names, or says why it cannot. */
export function useSessionReference(key: string | undefined, revision: number, read: Read,
  open: (key: string, hostId: string) => void, fail: (error: string) => void): void {
  React.useEffect(() => {
    const reference = sessionReference(key);
    if (!reference) return;
    let timer = 0, current = true;
    const ask = (attempt: number): void => {
      read(sessionReferencePath(reference)).then(
        found => { if (current) open(`${found.harness}:${found.id}`, found.hostId); },
        (error: Error) => {
          if (!current) return;
          const wait = referenceRetryMs(error.message, attempt);
          if (wait === undefined) fail(error.message);
          else timer = window.setTimeout(() => ask(attempt + 1), wait);
        });
    };
    ask(0);
    return () => { current = false; window.clearTimeout(timer); };
  }, [key, revision]);
}
