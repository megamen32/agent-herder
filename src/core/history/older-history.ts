export const latestHistoryHarnesses: ReadonlySet<string> = new Set(["codex", "claude", "opencode", "zcode"]);

export function historyPageRange(total: number, limit: number, boundary: number | undefined, latest: boolean) {
  const start = latest ? Math.max(0, (boundary ?? total) - limit) : boundary ?? 0;
  const end = latest ? boundary ?? total : Math.min(total, start + limit);
  const next = latest ? start : end;
  return { start, end, next, hasMore: latest ? start > 0 : end < total };
}

export function validHistoryCursor(cursor: unknown): cursor is string {
  return typeof cursor === "string" && cursor.trim().length > 0 && cursor.length <= 4096 && !/[\x00-\x1f\x7f]/u.test(cursor);
}

export function shouldLoadOlder(scrollTop: number, cursor: unknown, loading: boolean) {
  return scrollTop <= 64 && !loading && validHistoryCursor(cursor);
}

export function prependHistory<T extends {eventId: string}>(current: T[], older: T[]): T[] {
  const seen = new Set(current.map(event => event.eventId));
  const extra = older.filter(event => {
    if (seen.has(event.eventId)) return false;
    seen.add(event.eventId);
    return true;
  });
  return [...extra, ...current];
}
