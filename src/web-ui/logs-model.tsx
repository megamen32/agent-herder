export type LogRow = {
  time: string;
  last_time: string;
  level: "error" | "warn" | "info" | "debug";
  priority: number;
  pid: number | null;
  target: string;
  message: string;
  count: number;
};

export type LogContent = { rows: LogRow[] | null; lines: string[] };

export function normalizeLogs(data: { rows?: LogRow[]; lines?: string[] }): LogContent {
  return Array.isArray(data.rows)
    ? { rows: data.rows, lines: [] }
    : { rows: null, lines: Array.isArray(data.lines) ? data.lines : [] };
}

export function filterLogs(content: LogContent, filter: string): LogContent {
  const needle = filter.trim().toLowerCase();
  if (!needle) return content;
  return content.rows !== null
    ? { rows: content.rows.filter((row) => `${row.message}\n${row.target}`.toLowerCase().includes(needle)), lines: [] }
    : { rows: null, lines: content.lines.filter((line) => line.toLowerCase().includes(needle)) };
}

export function formatLogTime(time: string): string {
  return time.match(/(?:^|[T\s])(\d{2}:\d{2}:\d{2})/)?.[1] ?? (time || "—");
}

export function levelClass(level: string): string {
  return ["error", "warn", "info", "debug"].includes(level) ? `log-level log-level-${level}` : "log-level";
}
