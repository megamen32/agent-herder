/**
 * The error of the read of a session, as the owner reads it.
 *
 * The panel speaks to the owner in the words of the owner. The code of the
 * backend is not a sentence: «Session not found» tells the owner nothing
 * about what to do, and it says nothing about the session that was chosen.
 * The text here names the state and the way out.
 */

import { referenceErrors } from "./session-reference.js";
/** The reason of the failure of the read, and what the owner does next. */
export type SessionOpenError = { reason: string; hint: string };

/** A source that cannot be read now answers the same on every poll: refresh waits for a new selection. */
export const pausesDetailPolling = (error: string | undefined): boolean => error === "source_unavailable";

/** Known answers of the backend, in order, and what the owner reads for each. */
const known: readonly [(error: string) => boolean, SessionOpenError][] = [ ...referenceErrors,
  [pausesDetailPolling, { reason: "Источник недоступен: чат открыт в ChatGPT",
    hint: "Пастух сейчас не может прочитать этот чат. Продолжайте в ChatGPT; история появится здесь, когда чтение восстановится. Чтобы проверить снова, выберите чат ещё раз." }],
  [error => /not found/i.test(error), { reason: "Этого чата нет на его машине",
    hint: "Что делать: откройте «Машины» и проверьте, что машина чата на связи, затем выберите чат ещё раз." }],
  [error => /timeout|timed out|abort/i.test(error), { reason: "Чат не ответил вовремя", hint: "Что делать: выберите чат ещё раз." }],
];

/** The error of the read of the session, as the owner reads it. */
export function sessionDetailsErrorText(error: string | undefined): SessionOpenError | null {
  if (!error) return null;
  return known.find(([matches]) => matches(error))?.[1]
    ?? { reason: "Не удалось открыть чат", hint: "Что делать: обновите страницу и выберите чат ещё раз." };
}

/**
 * The empty inspector, as the owner reads it.
 *
 * A session that was chosen and did not open is not «no session chosen»: the
 * owner chose one, and the panel says what happened to it.
 */
export function emptyInspectorText(activeKey: string | undefined, error: string | undefined): string {
  if (!activeKey) return "Чат не выбран.";
  const failure = sessionDetailsErrorText(error);
  if (!failure) return "Чат открывается…";
  return "Чат не открылся. Что делать, сказано в окне чата.";
}
