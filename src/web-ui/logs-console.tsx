import * as React from "react";
import "./logs-console.css";
import { plural } from "./projects-settings.js";
import { processTitle, runReason } from "./workflow-screen.js";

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
const KEY_VALUE = /(^|\s)([A-Za-z_][\w.-]*)=("(?:[^"\\]|\\.)*"|\S+?)[;,]?(?=\s|$)/g;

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
  const trimmed = prefix
    .trim()
    .replace(/^(?:herder-http|herder)[\s:]+(?=\S)/, "")
    .replace(/^herder-http$/, "herder")
    .replace(/^(?:warn(?:ing)?|info|error|debug|trace)\s+(?=\S)/i, "");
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
  const component = parsed.component || normalizeComponent(row.target === row.unit ? "" : row.target) || "herder";
  return {
    id: row.cursor ?? `${row.time}#${index}#${row.message.length}`,
    time: row.time,
    lastTime: row.last_time || row.time,
    level: inferLevel(row, parsed, row.message),
    component,
    text: parsed.text,
    fields: parsed.fields,
    sessions: sessionRefs(parsed, row.message),
    template: messageTemplate({ ...parsed, component }),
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
  const merged = last && last.raw === first.raw && last.level === first.level && last.component === first.component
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

export function warningSummary(events: readonly LogEvent[]): string {
  const warnings = events.filter((event) => event.level === "warn");
  const count = warnings.reduce((total, event) => total + event.count, 0);
  if (!count) return "";
  const top = summarizePatterns(warnings, new Set())[0];
  const line = top ? plainLogLine({ component: top.component, text: top.sample }) : undefined;
  const total = `${count} ${plural(count, "предупреждение", "предупреждения", "предупреждений")}`;
  return line?.what && line.what !== "служебная запись" ? `${total}, больше всего: ${line.what}` : total;
}

export function humanLogText(text: string): string {
  return text.replaceAll("_", " ").replace(/^(?:start|end)\s*·\s*/i, "").replace(/\s*·\s*(?:error|failed)$/i, "").replace(/\bsession messages\b/gi, "сообщения чатов").replace(/\bsession status\b/gi, "статус чата").replace(/\bcompleted\b/gi, "завершено").trim();
}

function humanComponent(component: string): string {
  return component === "owner admission" ? "Пастух" : humanLogText(component);
}

const OWNER_METHODS: Record<string, string> = {
  stop: "остановка чата", "goal set": "запись цели", "goal list": "список целей", "session list": "список чатов", "deliver message": "доставка сообщения",
  "mailbox read": "чтение почты", "mailbox post": "отправка письма", create: "создание чата", "search sessions": "поиск чатов", session: "чтение чата", "resource status": "состояние ресурса",
};
const LINE_RULES: ReadonlyArray<readonly [RegExp, (match: RegExpExecArray) => readonly [who: string, what: string]]> = [
  [/^parent callback scan\|/, () => ["Пастух", "проверяет ответы дочерних чатов"]],
  [/^parent callback read\|/, () => ["Пастух", "читает ответ дочернего чата"]],
  [/^parent callback event\|/, () => ["Пастух", "получил событие от дочернего чата"]],
  [/^stall watchdog\|0 targets/, () => ["Сторож зависаний", "проверять нечего"]],
  [/^stall watchdog\|(\d+) targets/, (m) => ["Сторож зависаний", `проверяет чатов: ${m[1]}`]],
  [/^stall watchdog\|scope busy/, () => ["Сторож зависаний", "занят, повторит позже"]],
  [/^auth trace\|auth accepted/, () => ["Вход", "доступ подтверждён"]],
  [/^env\|authority\b/, () => ["Пастух", "замер времени служебных операций"]],
  [/^env\|chatgpt bridge/, () => ["Пастух", "связь с ChatGPT"]],
  [/^env\|mailbox wake held/, () => ["Почта", "пробуждение чата отложено"]],
  [/^env\|mailbox wake choice/, () => ["Почта", "выбирает, кого разбудить"]],
  [/^env\|mailbox caller names no session/, () => ["Почта", "письмо без указания чата"]],
  [/^env\|archive sweep/, () => ["Пастух", "уборка архива"]],
  [/^env\|browser chat config/, () => ["Браузерный чат", "ответы выключены: нет настройки"]],
  [/^reads\|(\d+) session reads in a minute/, (m) => ["Пастух", `${m[1]} ${plural(Number(m[1]), "чтение", "чтения", "чтений")} чатов за минуту`]],
  [/^ahap\|remote read error/, () => ["Другая машина", "ошибка чтения"]],
];
const LATIN_WORD = /[A-Za-z]{3,}/;

/** Who wrote a line and what it says, in plain Russian; unknown internal words become «служебная запись» (the raw line stays in the details). */
export function plainLogLine(event: Pick<LogEvent, "component" | "text">): { who: string; what: string } {
  const key = `${event.component}|${event.text}`;
  for (const [pattern, words] of LINE_RULES) {
    const match = pattern.exec(key);
    if (match) { const [who, what] = words(match); return { who, what }; }
  }
  const [head = "", ...tail] = humanLogText(event.text).split(" · ");
  const text = [OWNER_METHODS[head] ?? head, ...tail].filter(Boolean).join(" · ");
  const component = humanComponent(event.component);
  const who = LATIN_WORD.test(component) ? "Пастух" : component;
  return { who, what: LATIN_WORD.test(text) || (!text && who !== component) ? "служебная запись" : text };
}

export type FoldedEvent = LogEvent & { members: LogEvent[]; label: { who: string; what: string } };
const FINISHED = / · завершено$/;
/** Neighbouring lines that read the same (the start and the end of one request too) become one line with a count and the time span. */
export function foldNeighbours(events: readonly LogEvent[]): FoldedEvent[] {
  const folded: FoldedEvent[] = [], keys: string[] = [];
  for (const event of events) {
    const line = plainLogLine(event), what = line.what.replace(FINISHED, ""), key = `${event.level}|${line.who}|${what}`;
    const last = folded.length - 1;
    if (last >= 0 && keys[last] === key) folded[last] = { ...folded[last], count: folded[last].count + event.count, lastTime: event.lastTime, members: [...folded[last].members, event], label: { who: line.who, what } };
    else { folded.push({ ...event, members: [event], label: line }); keys.push(key); }
  }
  return folded;
}

export type LevelChoice = "important" | "normal" | "all" | LogLevel | "custom";
const LEVEL_CHOICES: Record<"important" | "normal" | "all", readonly LogLevel[]> = { important: ["error", "warn"], normal: ["error", "warn", "info"], all: LOG_LEVELS };
/** «Важное» is errors and warnings only; «Важное и обычное» adds info. */
export function levelsForChoice(choice: LevelChoice): Set<LogLevel> {
  return new Set(choice === "custom" ? LEVEL_CHOICES.important : choice in LEVEL_CHOICES ? LEVEL_CHOICES[choice as keyof typeof LEVEL_CHOICES] : [choice as LogLevel]);
}
export function levelChoice(levels: ReadonlySet<LogLevel>): LevelChoice {
  const same = (list: readonly LogLevel[]) => list.length === levels.size && list.every(level => levels.has(level));
  const named = (Object.keys(LEVEL_CHOICES) as Array<keyof typeof LEVEL_CHOICES>).find(name => same(LEVEL_CHOICES[name]));
  return named ?? (levels.size === 1 ? [...levels][0] : "custom");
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

// ---- view ----

type LogsResponse = { at: string; truncated: boolean; cursor?: string | null; error?: string; rows?: LogRow[]; lines?: string[] };

// If journald rejects the saved cursor, replace the window instead of polling
// the same unusable cursor forever. Other HTTP and transport errors still surface.
export async function readLogWindow(
  request: (params: URLSearchParams) => Promise<Response>,
  lines: number,
  since: string,
  after: string | null,
  current: () => boolean = () => true,
): Promise<{ data: LogsResponse; incremental: boolean }> {
  const read = async (cursor: string | null) => {
    const params = new URLSearchParams({ lines: String(lines), level: "debug" });
    if (cursor) params.set("after", cursor);
    else if (since) params.set("since", since);
    const response = await request(params);
    const data = (await response.json().catch(() => undefined)) as LogsResponse | undefined;
    return { response, data };
  };
  let result = await read(after);
  if (after && result.response.status === 503 && result.data?.error === "journal_unavailable" && current()) {
    after = null;
    result = await read(null);
  }
  const { response, data } = result;
  if (!response.ok || !data) throw new Error(data?.error ?? `HTTP ${response.status}`);
  if (data.error) throw new Error(data.error);
  return { data, incremental: Boolean(after) && typeof data.cursor === "string" };
}

type StoppedRun = { id: string; state: string; updated_at_ms: number; error?: string | null; metadata?: { workflow?: string } | null };
export type StoppedProcess = { name: string; title: string; reason: string; count: number; lastMs: number };
/** What stopped work within a day: one row per process and reason, the latest first. */
export function stoppedToday(runs: readonly StoppedRun[], nowMs: number): StoppedProcess[] {
  const rows = new Map<string, StoppedProcess>();
  for (const run of new Map(runs.map((item) => [item.id, item])).values()) {
    if (!["failed", "interrupted"].includes(run.state) || nowMs - run.updated_at_ms > 86_400_000) continue;
    const name = run.metadata?.workflow ?? "", title = processTitle(name), reason = runReason(run.error ?? undefined);
    const known = rows.get(`${name}\n${reason}`);
    rows.set(`${name}\n${reason}`, { name, title, reason, count: (known?.count ?? 0) + 1, lastMs: Math.max(known?.lastMs ?? 0, run.updated_at_ms) });
  }
  return [...rows.values()].sort((a, b) => b.lastMs - a.lastMs);
}

/** The answer most people open the journal for, before the technical records. */
function StoppedWork() {
  const [rows, setRows] = React.useState<StoppedProcess[]>();
  const [failed, setFailed] = React.useState(false);
  React.useEffect(() => {
    let current = true;
    const load = () => void Promise.all(["failed", "interrupted"].map(async (state) => {
      const answer = await fetch(`/api/workflow-runs?state=${state}&limit=500`, { cache: "no-store", signal: AbortSignal.timeout(30_000) });
      if (!answer.ok) throw new Error(String(answer.status));
      return ((await answer.json()) as { runs?: StoppedRun[] }).runs ?? [];
    })).then((pages) => { if (current) setRows(stoppedToday(pages.flat(), Date.now())); }, () => { if (current) setFailed(true); });
    load();
    const timer = window.setInterval(() => { if (!document.hidden) load(); }, 60_000);
    return () => { current = false; window.clearInterval(timer); };
  }, []);
  return <section className="log-stopped" aria-label="Что остановилось за сутки"><h2 className="section-title">Что остановилось за сутки</h2>
    {!rows && <p className="hint" role="status">{failed ? "Не удалось узнать, что останавливалось. Откройте страницу ещё раз." : "Смотрю, что останавливалось…"}</p>}
    {rows?.length === 0 && <p className="hint">Ни один процесс не остановился.</p>}
    {!!rows?.length && <ul className="rows">{rows.map((row) => <li key={row.name + row.reason}>
      <span className="row-top"><strong>{row.title}</strong><span className="state bad">{row.count > 1 ? `${row.count} ${plural(row.count, "раз", "раза", "раз")}` : "Остановился"}</span></span>
      <span className="row-sub">{row.reason} · {row.count > 1 ? "последний раз " : ""}{new Date(row.lastMs).toLocaleString("ru", { day: "numeric", month: "long", hour: "2-digit", minute: "2-digit" })}</span></li>)}</ul>}
    <p className="hint"><a href="/?page=workflows">Все процессы</a> · <a href="/?page=unfinished">Застрявшие дела</a></p>
    <h2 className="section-title">Технические записи</h2></section>;
}

const SINCE_OPTIONS = [
  { value: "5 min ago", label: "5 минут" },
  { value: "15 min ago", label: "15 минут" },
  { value: "60 min ago", label: "час" },
  { value: "6 hours ago", label: "6 часов" },
  { value: "", label: "вся лента" },
];
const LINE_OPTIONS = [500, 1000, 2000];
const KEEP_EVENTS = 10_000;
const PAGE = 300;
const POLL_MS = 4000;
const MUTED_KEY = "herder.logs.muted";

function readMuted(): Set<string> {
  try {
    const value: unknown = JSON.parse(window.localStorage.getItem(MUTED_KEY) ?? "[]");
    return new Set(Array.isArray(value) ? value.filter((item): item is string => typeof item === "string") : []);
  } catch {
    return new Set();
  }
}

function toggle<T>(set: ReadonlySet<T>, value: T): Set<T> {
  const next = new Set(set);
  if (next.has(value)) next.delete(value); else next.add(value);
  return next;
}

const LogEventRow = React.memo(function LogEventRow({ event, onSession, onMute, onPattern }: {
  event: FoldedEvent; onSession: (session: string) => void; onMute: (template: string) => void; onPattern: (template: string) => void;
}) {
  const line = event.label;
  const span = event.count > 1 && formatLogTime(event.lastTime) !== formatLogTime(event.time) ? `${formatLogTime(event.time)}–${formatLogTime(event.lastTime)}` : formatLogTime(event.time);
  return (
    <details className={`log-row log-row-${event.level}`}>
      <summary>
        <time dateTime={event.time} title={event.time}>{span}</time>
        <span className={levelClass(event.level)}>{LEVEL_LABELS[event.level]}</span>
        <span className="log-component" title={line.who}>{line.who}</span>
        <span className="log-message">
          {line.what && <span className="log-text">{line.what}</span>}
        </span>
        <span className="log-count">{event.count > 1 ? `×${event.count}` : ""}</span>
      </summary>
      <div className="log-detail">
        {event.members.length > 1
          ? <pre className="log-raw">{event.members.slice(-100).map((member) => `${formatLogTime(member.time)}  ${member.raw}`).join("\n")}</pre>
          : <pre className="log-raw">{event.raw}</pre>}
        {event.fields.length > 0 && (
          <dl className="log-fields">{event.fields.map(([key, value]) => <React.Fragment key={key}><dt>{key}</dt><dd>{value}</dd></React.Fragment>)}</dl>
        )}
        <div className="log-detail-actions">
          {event.sessions.map((session) => <button key={session} className="quiet-button" onClick={() => onSession(session)}>Только {session}</button>)}
          <button className="quiet-button" onClick={() => onPattern(event.template)}>Только такие</button>
          <button className="quiet-button" onClick={() => onMute(event.template)}>Скрыть такие</button>
          <span className="log-detail-meta">{event.count > 1 && `${formatLogTime(event.time)}–${formatLogTime(event.lastTime)} · `}{event.pid != null && `PID ${event.pid}`}</span>
        </div>
      </div>
    </details>
  );
});

export function LogsConsole(): React.ReactElement {
  const [events, setEvents] = React.useState<LogEvent[]>([]);
  const [at, setAt] = React.useState("");
  const [error, setError] = React.useState("");
  const [loading, setLoading] = React.useState(false);
  const [paused, setPaused] = React.useState(false);
  const [lineCount, setLineCount] = React.useState(1000);
  const [since, setSince] = React.useState("6 hours ago");
  const [view, setView] = React.useState<"feed" | "summary">("feed");
  const [limit, setLimit] = React.useState(PAGE);
  const [filter, setFilter] = React.useState<LogFilter>(() => ({ levels: levelsForChoice("important"), component: "", session: "", template: "", text: "", muted: readMuted() }));
  const cursorRef = React.useRef<string | null>(null);
  const bodyRef = React.useRef<HTMLDivElement | null>(null);
  const stickRef = React.useRef(true);
  const busyRef = React.useRef(false);
  // Bumped on every reset: answers to older requests are dropped.
  const generationRef = React.useRef(0);

  const fetchLogs = React.useCallback(async (reset: boolean) => {
    if (busyRef.current && !reset) return;
    const generation = reset ? ++generationRef.current : generationRef.current;
    const current = () => generation === generationRef.current;
    busyRef.current = true;
    setLoading(true);
    try {
      const { data, incremental } = await readLogWindow(
        (params) => fetch(`/api/logs?${params.toString()}`, { cache: "no-store", signal: AbortSignal.timeout(10_000) }),
        lineCount, since, reset ? null : cursorRef.current, current,
      );
      if (!current()) return;
      const incoming = responseRows(data).map(toEvent);
      setEvents((previous) => (incremental ? mergeEvents(previous, incoming, KEEP_EVENTS) : incoming.slice(-KEEP_EVENTS)));
      cursorRef.current = typeof data.cursor === "string" ? data.cursor : null;
      setAt(data.at);
      setError("");
    } catch (cause) {
      if (current()) setError(cause instanceof Error ? `Логи недоступны: ${cause.message}` : "Логи недоступны.");
    } finally {
      if (current()) {
        busyRef.current = false;
        setLoading(false);
      }
    }
  }, [lineCount, since]);

  React.useEffect(() => {
    cursorRef.current = null;
    void fetchLogs(true);
  }, [fetchLogs]);

  React.useEffect(() => {
    if (paused) return;
    const id = window.setInterval(() => { if (!document.hidden) void fetchLogs(false); }, POLL_MS);
    return () => window.clearInterval(id);
  }, [fetchLogs, paused]);

  React.useEffect(() => {
    try { window.localStorage.setItem(MUTED_KEY, JSON.stringify([...filter.muted])); } catch { /* storage is optional */ }
  }, [filter.muted]);

  const filtered = React.useMemo(() => filterEvents(events, filter), [events, filter]);
  const facets = React.useMemo(() => logFacets(events, filter), [events, filter]);
  const patterns = React.useMemo(() => (view === "summary" ? summarizePatterns(events.filter((e) => matchesFilter(e, { ...filter, template: "", muted: new Set() })), filter.muted) : []), [events, filter, view]);
  const priority = [...filtered].sort((a, b) => SEVERITY[a.level] - SEVERITY[b.level] || a.time.localeCompare(b.time));
  const { visible, hidden } = tailWindow(priority, limit);
  const lines = foldNeighbours(visible);
  const mutedCount = React.useMemo(() => events.filter((e) => filter.muted.has(e.template)).length, [events, filter.muted]);
  const warnings = React.useMemo(() => warningSummary(events), [events]);

  React.useEffect(() => {
    if (view === "feed" && stickRef.current && bodyRef.current) bodyRef.current.scrollTop = bodyRef.current.scrollHeight;
  }, [visible, view]);

  const update = (patch: Partial<LogFilter>) => { setFilter((current) => ({ ...current, ...patch })); setLimit(PAGE); };
  const onSession = React.useCallback((session: string) => update({ session }), []);
  const onPattern = React.useCallback((template: string) => { update({ template }); setView("feed"); }, []);
  const onMute = React.useCallback((template: string) => setFilter((current) => ({ ...current, muted: toggle(current.muted, template) })), []);
  const onScroll = () => {
    const el = bodyRef.current;
    if (el) stickRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
  };

  return (
    <section className="logs-console" aria-label="Журнал">
        <StoppedWork/>
        <div className="logs-console-controls">
          <label className="field log-search">Поиск<input type="search" placeholder="Найти в журнале" value={filter.text} onChange={(e) => update({ text: e.target.value })} /></label>
          <label className="field">Уровень<select value={levelChoice(filter.levels)} onChange={(e) => update({ levels: levelsForChoice(e.target.value as LevelChoice) })}><option value="important">Важное</option><option value="normal">Важное и обычное</option><option value="all">Все уровни</option>{levelChoice(filter.levels) === "custom" && <option value="custom" disabled>Выбрано вручную</option>}{LOG_LEVELS.map((level) => <option key={level} value={level}>{LEVEL_LABELS[level]}</option>)}</select></label>
          <label className="field">Период<select value={since} onChange={(e) => setSince(e.target.value)}>{SINCE_OPTIONS.map((o) => <option key={o.label} value={o.value}>{o.label}</option>)}</select></label>
          <button className="btn" aria-pressed={paused} onClick={() => setPaused((p) => !p)}>{paused ? "Продолжить" : "Пауза"}</button>
        </div>
        <details className="log-extra-filters"><summary>Фильтры</summary><div className="logs-console-controls">
          <label className="field">Компонент<select value={filter.component} onChange={(e) => update({ component: e.target.value })}>
            <option value="">все</option>
            {facets.components.map((f) => <option key={f.value} value={f.value}>{f.value} ({f.count})</option>)}
          </select></label>
          <label className="field">Чат<select value={filter.session} onChange={(e) => update({ session: e.target.value })}>
            <option value="">все</option>
            {facets.sessions.slice(0, 200).map((f) => <option key={f.value} value={f.value}>{f.value} ({f.count})</option>)}
          </select></label>
          <label className="field">Первая загрузка<select value={lineCount} onChange={(e) => setLineCount(Number(e.target.value))}>{LINE_OPTIONS.map((n) => <option key={n} value={n}>{n} строк</option>)}</select></label>
          <button className="btn" disabled={loading} onClick={() => void fetchLogs(false)}>{loading ? "Обновляю…" : "Обновить"}</button>
        </div></details>
        {warnings && <p className="notice wait log-warning-summary">{warnings}</p>}
      <div className="tabs" role="tablist" aria-label="Вид журнала">
        <button role="tab" aria-selected={view === "feed"} onClick={() => setView("feed")}>Лента</button>
        <button role="tab" aria-selected={view === "summary"} onClick={() => setView("summary")}>Сводка повторов</button>
      </div>
      <div className="logs-console-bar">
        <div className="log-level-chips" role="group" aria-label="Уровни">
          {LOG_LEVELS.map((level) => (
            <button key={level} className={`log-chip ${levelClass(level)}`} aria-pressed={filter.levels.has(level)} onClick={() => update({ levels: toggle(filter.levels, level) })}>
              {LEVEL_LABELS[level]} <b>{facets.levels[level]}</b>
            </button>
          ))}
        </div>
        {(filter.component || filter.session || filter.template) && (
          <button className="quiet-button" onClick={() => update({ component: "", session: "", template: "" })}>Сбросить фильтры ✕</button>
        )}
        {mutedCount > 0 && <button className="quiet-button" onClick={() => setFilter((c) => ({ ...c, muted: new Set() }))}>Скрыто шумом: {mutedCount} · показать</button>}
      </div>
      {error && <div className="logs-console-error" role="alert">{error}</div>}
      {view === "feed" ? (
        <div className="logs-console-body" ref={bodyRef} role="log" tabIndex={0} onScroll={onScroll}>
          {hidden > 0 && <button className="quiet-button log-more" onClick={() => setLimit((n) => n + PAGE * 2)}>Показать ещё {Math.min(hidden, PAGE * 2)} ранних (скрыто {hidden})</button>}
          {visible.length === 0 && !loading && <div className="log-empty">{levelChoice(filter.levels) === "important" ? "Ошибок и предупреждений нет. Остальные записи — в уровне «Все уровни»." : "Нет записей под эти фильтры."}</div>}
          {lines.map((event) => <LogEventRow key={event.id} event={event} onSession={onSession} onMute={onMute} onPattern={onPattern} />)}
        </div>
      ) : (
        <div className="logs-console-body logs-summary">
          <table>
            <thead><tr><th>Раз</th><th>Уровень</th><th>Компонент</th><th>Пример</th><th>Последний</th><th /></tr></thead>
            <tbody>
              {patterns.slice(0, 200).map((p) => (
                <tr key={p.template} className={p.muted ? "log-pattern-muted" : undefined}>
                  <td className="log-count">{p.count}</td>
                  <td><span className={levelClass(p.level)}>{LEVEL_LABELS[p.level]}</span></td>
                  <td className="log-component">{plainLogLine({ component: p.component, text: p.sample }).who}</td>
                  <td className="log-pattern-sample" title={p.sample}>{plainLogLine({ component: p.component, text: p.sample }).what || p.sample}</td>
                  <td>{formatLogTime(p.lastTime)}</td>
                  <td className="log-pattern-actions">
                    <button className="quiet-button" onClick={() => onPattern(p.template)}>Показать</button>
                    <button className="quiet-button" onClick={() => onMute(p.template)}>{p.muted ? "Вернуть" : "Скрыть"}</button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      <footer className="logs-console-footer">
        <span>Показано {visible.length} из {filtered.length} (в памяти {events.length})</span>
        <span>Обновлено: {at ? formatLogTime(at) : "—"}</span>
        <span>{paused ? "На паузе" : "Обновляется само"}</span>
      </footer>
    </section>
  );
}
