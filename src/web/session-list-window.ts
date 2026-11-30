/**
 * The budget of the answer of the list, in bytes.
 *
 * The size of a session is not uniform: a session with a long history is
 * much heavier than a fresh one. The window is bounded by the bytes as well
 * as by the count, so the answer of the panel stays inside the budget
 * whatever the data of the node looks like.
 */
const SESSION_LIST_BYTE_BUDGET = 300 * 1024;

/**
 * The window of the list that the panel receives.
 *
 * The window is at most the asked count of sessions and at most the byte
 * budget: a session that does not fit ends the window, and the rest of the
 * list is loaded by the next request.
 */
export function sessionListWindow<T>(sessions: T[], limit: number): T[] {
  const visible: T[] = [];
  let bytes = 0;
  for (const session of sessions) {
    if (visible.length >= limit) break;
    const size = Buffer.byteLength(JSON.stringify(session) ?? "");
    if (visible.length > 0 && bytes + size > SESSION_LIST_BYTE_BUDGET) break;
    visible.push(session);
    bytes += size;
  }
  return visible;
}
