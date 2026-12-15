// Pure model of the logs console: turns raw journal rows into readable events,
// infers levels (herder-http writes everything to stderr, so the journal marks
// nearly all of it INFO), extracts components, fields and session references,
// and filters/summarises them. No I/O here.

export type LogLevel = "error" | "warn" | "info" | "debug";

export const LOG_LEVELS: readonly LogLevel[] = ["error", "warn", "info", "debug"];

export type LogRow = {
  time: string;
  last_time: string;
  level: LogLevel;
  priority: number;
  pid: number | null;
  target: string;
  unit?: string;
  message: string;
  count: number;
  cursor?: string;
};

export type LogField = readonly [key: string, value: string];

export type LogEvent = {
  id: string;
  time: string;
  lastTime: string;
  level: LogLevel;
  component: string;
  text: string;
  fields: LogField[];
  sessions: string[];
  template: string;
  count: number;
  raw: string;
  pid: number | null;
};

export type ParsedMessage = { component: string; text: string; fields: LogField[] };

const TEXT_KEYS = ["msg", "message", "event", "method", "reason", "error"];
const LEVEL_KEYS = ["level", "severity", "lvl"];
const COMPONENT_KEYS = ["component", "target", "module", "logger"];
const SESSION_KEY = /(^|_)(session|thread|turn|owner|instance|child|parent|harness)(_id|_ref)?$/i;
const SESSION_TEXT = /\b(?:session[:_][0-9a-zA-Z]{6,}|ses_[0-9A-Za-z]{6,}|chatgpt-[a-z0-9]+(?:-[a-z0-9]+)*)\b/g;
const KEY_VALUE = /(^|\s)([A-Za-z_][\w.-]*)=("(?:[^"\\]|\\.)*"|\S+)/g;

function fieldValue(value: unknown): string {
  if (typeof value === "string") return value;
  if (value === null || value === undefined) return "";
  return typeof value === "object" ? JSON.stringify(value) : String(value);
}

function jsonObject(text: string): Record<string, unknown> | null {
  if (!text.startsWith("{")) return null;
  try {
    const value: unknown = JSON.parse(text);
    return value && typeof value === "object" && !Array.isArray(value) ? (value as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

export function normalizeComponent(prefix: string): string {
  const trimmed = prefix.trim().replace(/^(?:herder-http|herder)[\s:]+(?=\S)/, "").replace(/^herder-http$/, "herder");
  return trimmed.replace(/^herder_/, "").replace(/_/g, " ").toLowerCase();
}

function fromJson(object: Record<string, unknown>, prefix: string): ParsedMessage {
  const key = COMPONENT_KEYS.find((name) => typeof object[name] === "string" && object[name]);
  const component = normalizeComponent(prefix || (key ? String(object[key]) : ""));
  const textParts = TEXT_KEYS.map((name) => fieldValue(object[name])).filter(Boolean);
  const fields = Object.entries(object)
    .filter(([name]) => prefix || name !== key)
    .map(([name, value]) => [name, fieldValue(value)] as const);
  return { component, text: textParts.join(" · "), fields };
}

export function parseKeyValues(text: string): { text: string; fields: LogField[] } {
  const fields: LogField[] = [];
  const rest = text.replace(KEY_VALUE, (_match, lead: string, key: string, value: string) => {
    fields.push([key, value.startsWith('"') ? value.slice(1, -1).replace(/\\(.)/g, "$1") : value]);
    return lead;
  });
  return { text: rest.replace(/\s{2,}/g, " ").trim(), fields };
}

const OUTCOME = /\s+((?:could not be|was not|not)\s+\w+|failed|failure|refused|unconfirmed|unavailable|denied|rejected|skipped|started|stopped|finished|done)$/i;

/** "wait rule reconciliation failed" → component "wait rule reconciliation", outcome "failed". */
export function splitOutcome(label: string): { component: string; outcome: string } {
  const match = OUTCOME.exec(label);
  return match && match.index > 0 ? { component: label.slice(0, match.index), outcome: match[1] } : { component: label, outcome: "" };
}

/** Splits `component: text key=value`, `prefix {json}` and bare JSON lines. */
export function parseMessage(message: string): ParsedMessage {
  const trimmed = message.trim();
  const whole = jsonObject(trimmed);
  if (whole) return fromJson(whole, "");
  const prefixed = /^([A-Za-z][\w .-]{0,48}?)\s+(\{[\s\S]*\})$/.exec(trimmed);
  const prefixedJson = prefixed ? jsonObject(prefixed[2]) : null;
  if (prefixed && prefixedJson) return fromJson(prefixedJson, prefixed[1]);
  const labelled = /^([A-Za-z][\w .-]{0,48}?):\s+([\s\S]*)$/.exec(trimmed);
  if (labelled && /^(herder|herder-http)$/i.test(labelled[1])) return parseMessage(labelled[2]);
  if (labelled && !/^(warning|error|warn)$/i.test(labelled[1])) {
    const { component, outcome } = splitOutcome(labelled[1]);
    const rest = parseKeyValues(labelled[2]);
    return { component: normalizeComponent(component), text: [outcome, rest.text].filter(Boolean).join(": "), fields: rest.fields };
  }
  return { component: "", ...parseKeyValues(trimmed) };
}

function levelFromName(value: string): LogLevel | null {
  const name = value.toLowerCase();
  if (/^(err|error|fatal|panic|crit|critical|alert|emerg)/.test(name)) return "error";
  if (/^warn/.test(name)) return "warn";
  if (/^(debug|trace)/.test(name)) return "debug";
  if (/^(info|notice)/.test(name)) return "info";
  return null;
}

/**
 * Journal priority wins when the process set one; for the default INFO
 * (priority 6) the level comes from the message itself.
 */
export function inferLevel(row: Pick<LogRow, "level" | "priority">, parsed: ParsedMessage, message: string): LogLevel {
  const declared = parsed.fields.find(([key]) => LEVEL_KEYS.includes(key.toLowerCase()));
  const named = declared ? levelFromName(declared[1]) : null;
  if (named) return named;
  if (row.priority !== 6) return row.level;
  const status = Number(parsed.fields.find(([key]) => key === "status")?.[1]);
  if (status >= 500) return "error";
  if (status >= 400) return "warn";
  const head = message.trimStart().slice(0, 400);
  if (/\b(panic(ked)?|fatal)\b/i.test(head)) return "error";
  if (/^warn(ing)?\b/i.test(head)) return "warn";
  const prose = `${parsed.component} ${parsed.text} ${parsed.fields.filter(([key]) => /reason|error|code|result/i.test(key)).map(([, value]) => value).join(" ")}`;
  if (/(fail|error|refused|could not|cannot|unconfirmed|denied|rejected|timed? ?out)/i.test(prose)) return "warn";
  return "info";
}

export function sessionRefs(parsed: ParsedMessage, message: string): string[] {
  const fromFields = parsed.fields
    .filter(([key, value]) => SESSION_KEY.test(key) && value && value.length <= 80 && !/\s/.test(value))
    .map(([, value]) => value);
  const fromText = message.match(SESSION_TEXT) ?? [];
  return [...new Set([...fromFields, ...fromText])];
}

/** Message shape without numbers and ids: groups the same event across rows. */
export function messageTemplate(parsed: ParsedMessage): string {
  const text = parsed.text.replace(/[0-9a-f]{8,}/gi, "#").replace(/\d+/g, "#");
  const keys = parsed.fields
    .filter(([key]) => !/^(time|ts|timestamp|request_id|elapsed_ms|started_at_ms|request)$/i.test(key))
    .map(([key, value]) => (TEXT_KEYS.includes(key) || key === "status" ? `${key}=${value}` : key));
  return [parsed.component, text, ...keys].join("|");
}

export function toEvent(row: LogRow, index: number): LogEvent {
  const parsed = parseMessage(row.message);
  return {
    id: row.cursor ?? `${row.time}#${index}#${row.message.length}`,
    time: row.time,
    lastTime: row.last_time || row.time,
    level: inferLevel(row, parsed, row.message),
    component: parsed.component || normalizeComponent(row.target === row.unit ? "" : row.target) || "herder",
    text: parsed.text,
    fields: parsed.fields,
    sessions: sessionRefs(parsed, row.message),
    template: messageTemplate(parsed),
    count: Math.max(1, row.count || 1),
    raw: row.message,
    pid: row.pid,
  };
}

/** Legacy servers return only flat text lines. */
export function lineToRow(line: string): LogRow {
  const match = /^(\S+T\S+)\s+(ERROR|WARN|INFO|DEBUG)\s+\S+\s+(.*)$/.exec(line);
  const level = (match?.[2].toLowerCase() ?? "info") as LogLevel;
  return { time: match?.[1] ?? "", last_time: "", level, priority: level === "info" ? 6 : 0, pid: null, target: "", message: match?.[3] ?? line, count: 1 };
}

export function responseRows(data: { rows?: LogRow[]; lines?: string[] }): LogRow[] {
  if (Array.isArray(data.rows)) return data.rows;
  return Array.isArray(data.lines) ? data.lines.map(lineToRow) : [];
}

/** Appends newly polled events, folding a repeat of the last one, and keeps at most `cap`. */
export function mergeEvents(previous: LogEvent[], incoming: LogEvent[], cap: number): LogEvent[] {
  if (incoming.length === 0) return previous;
  const last = previous[previous.length - 1];
  const [first, ...rest] = incoming;
  const merged = last && last.raw === first.raw && last.level === first.level
    ? [...previous.slice(0, -1), { ...last, count: last.count + first.count, lastTime: first.lastTime, id: first.id }, ...rest]
    : [...previous, ...incoming];
  return merged.length > cap ? merged.slice(merged.length - cap) : merged;
}

export type LogFilter = {
  levels: ReadonlySet<LogLevel>;
  component: string;
  session: string;
  template: string;
  text: string;
  muted: ReadonlySet<string>;
};

export function matchesFilter(event: LogEvent, filter: LogFilter, ignore: keyof LogFilter | "" = ""): boolean {
  const needle = filter.text.trim().toLowerCase();
  return (ignore === "levels" || filter.levels.has(event.level))
    && (ignore === "component" || !filter.component || event.component === filter.component)
    && (ignore === "session" || !filter.session || event.sessions.includes(filter.session))
    && (!filter.template || event.template === filter.template)
    && (filter.template !== "" || !filter.muted.has(event.template))
    && (!needle || `${event.component}\n${event.raw}`.toLowerCase().includes(needle));
}

export function filterEvents(events: readonly LogEvent[], filter: LogFilter): LogEvent[] {
  return events.filter((event) => matchesFilter(event, filter));
}

export type Facet = { value: string; count: number };

function countBy(values: Iterable<[string, number]>): Facet[] {
  const counts = new Map<string, number>();
  for (const [value, count] of values) counts.set(value, (counts.get(value) ?? 0) + count);
  return [...counts].map(([value, count]) => ({ value, count })).sort((a, b) => b.count - a.count || a.value.localeCompare(b.value));
}

/** Counts per facet, each computed with every other filter applied. */
export function logFacets(events: readonly LogEvent[], filter: LogFilter) {
  const pick = (ignore: keyof LogFilter) => events.filter((event) => matchesFilter(event, filter, ignore));
  return {
    levels: Object.fromEntries(LOG_LEVELS.map((level) => [level, pick("levels").filter((e) => e.level === level).reduce((n, e) => n + e.count, 0)])) as Record<LogLevel, number>,
    components: countBy(pick("component").map((e) => [e.component, e.count])),
    sessions: countBy(pick("session").flatMap((e) => e.sessions.map((s) => [s, e.count] as [string, number]))),
  };
}

export type LogPattern = { template: string; component: string; sample: string; level: LogLevel; count: number; lastTime: string; muted: boolean };

const SEVERITY: Record<LogLevel, number> = { error: 3, warn: 2, info: 1, debug: 0 };

/** Repeating messages grouped by shape, noisiest first. */
export function summarizePatterns(events: readonly LogEvent[], muted: ReadonlySet<string>): LogPattern[] {
  const groups = new Map<string, LogPattern>();
  for (const event of events) {
    const known = groups.get(event.template);
    groups.set(event.template, known
      ? { ...known, count: known.count + event.count, lastTime: event.lastTime, level: SEVERITY[event.level] > SEVERITY[known.level] ? event.level : known.level }
      : { template: event.template, component: event.component, sample: event.text || event.raw, level: event.level, count: event.count, lastTime: event.lastTime, muted: muted.has(event.template) });
  }
  return [...groups.values()].sort((a, b) => b.count - a.count);
}

const HIDDEN_CHIP_KEYS = new Set([...TEXT_KEYS, ...LEVEL_KEYS, ...COMPONENT_KEYS, "time", "ts", "timestamp", "request_id", "started_at_ms"]);

/** Fields worth showing inline; the rest stay in the expanded record. */
export function chipFields(event: Pick<LogEvent, "fields">, max = 8): LogField[] {
  return event.fields
    .filter(([key]) => !HIDDEN_CHIP_KEYS.has(key))
    .slice(0, max)
    .map(([key, value]) => [key, value.length > 48 ? `${value.slice(0, 47)}…` : value] as const);
}

export function tailWindow<T>(items: readonly T[], limit: number): { visible: T[]; hidden: number } {
  const start = Math.max(0, items.length - limit);
  return { visible: items.slice(start), hidden: start };
}

/** Local wall-clock time; unparsable values keep their own HH:MM:SS. */
export function formatLogTime(time: string, timeZone?: string): string {
  const date = new Date(time);
  if (!time || Number.isNaN(date.getTime())) return time.match(/(?:^|[T\s])(\d{2}:\d{2}:\d{2})/)?.[1] ?? (time || "—");
  return date.toLocaleTimeString("ru-RU", { hour12: false, timeZone });
}

export function levelClass(level: string): string {
  return (LOG_LEVELS as readonly string[]).includes(level) ? `log-level log-level-${level}` : "log-level";
}

export const LEVEL_LABELS: Record<LogLevel, string> = { error: "Ошибки", warn: "Предупреждения", info: "Инфо", debug: "Отладка" };
