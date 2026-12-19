/**
 * The error of the read of a session, as the owner reads it.
 *
 * The panel speaks to the owner in the words of the owner. The code of the
 * backend is not a sentence: «Session not found» tells the owner nothing
 * about what to do, and it says nothing about the session that was chosen.
 * The text here names the state and the way out.
 */

/** The reason of the failure of the read, and what the owner does next. */
export type SessionOpenError = { reason: string; hint: string };

/** A source that cannot be read now answers the same on every poll: refresh waits for a new selection. */
export const pausesDetailPolling = (error: string | undefined): boolean => error === "source_unavailable";

/** Known answers of the backend, in order, and what the owner reads for each. */
const known: readonly [(error: string) => boolean, SessionOpenError][] = [
  [pausesDetailPolling, { reason: "Источник недоступен: чат открыт в ChatGPT",
    hint: "herder сейчас не может прочитать этот чат. Продолжайте в ChatGPT; история появится здесь, когда чтение восстановится. Чтобы проверить снова, выберите чат ещё раз." }],
  [error => /not found/i.test(error), { reason: "Сессия не найдена на этой машине",
    hint: "Что делать: проверьте, что машина сессии подтверждена в кабинете флота, и откройте сессию на той машине." }],
  [error => /timeout|timed out|abort/i.test(error), { reason: "Сессия не ответила вовремя", hint: "Что делать: повторите выбор сессии." }],
];

/** The error of the read of the session, as the owner reads it. */
export function sessionDetailsErrorText(error: string | undefined): SessionOpenError | null {
  if (!error) return null;
  return known.find(([matches]) => matches(error))?.[1]
    ?? { reason: `Не удалось открыть сессию: ${error}`, hint: "Что делать: проверьте, что herder отвечает, и повторите выбор сессии." };
}

/**
 * The empty inspector, as the owner reads it.
 *
 * A session that was chosen and did not open is not «no session chosen»: the
 * owner chose one, and the panel says what happened to it.
 */
export function emptyInspectorText(activeKey: string | undefined, error: string | undefined): string {
  if (!activeKey) return "Сессия не выбрана.";
  const failure = sessionDetailsErrorText(error);
  if (!failure) return "Сессия выбрана, но ещё открывается.";
  return `${failure.reason}. ${failure.hint}`;
}
