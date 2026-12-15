import * as React from "react";
import "./logs-console.css";
import {
  chipFields, filterEvents, formatLogTime, LEVEL_LABELS, levelClass, LOG_LEVELS, logFacets, mergeEvents, responseRows,
  summarizePatterns, tailWindow, toEvent, type LogEvent, type LogFilter, type LogLevel, type LogRow,
} from "./logs-model.js";

type LogsResponse = { at: string; truncated: boolean; cursor?: string | null; error?: string; rows?: LogRow[]; lines?: string[] };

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
  event: LogEvent; onSession: (session: string) => void; onMute: (template: string) => void; onPattern: (template: string) => void;
}) {
  return (
    <details className={`log-row log-row-${event.level}`}>
      <summary>
        <time dateTime={event.time} title={event.time}>{formatLogTime(event.time)}</time>
        <span className={levelClass(event.level)}>{event.level}</span>
        <span className="log-component" title={event.component}>{event.component}</span>
        <span className="log-message">
          {event.text && <span className="log-text">{event.text}</span>}
          {chipFields(event).map(([key, value]) => (
            <span className="log-field" key={key}><span className="log-field-key">{key}</span>={value}</span>
          ))}
        </span>
        <span className="log-count">{event.count > 1 ? `×${event.count}` : ""}</span>
      </summary>
      <div className="log-detail">
        <pre className="log-raw">{event.raw}</pre>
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
  const [since, setSince] = React.useState("15 min ago");
  const [view, setView] = React.useState<"feed" | "summary">("feed");
  const [limit, setLimit] = React.useState(PAGE);
  const [filter, setFilter] = React.useState<LogFilter>(() => ({ levels: new Set<LogLevel>(["error", "warn", "info"]), component: "", session: "", template: "", text: "", muted: readMuted() }));
  const cursorRef = React.useRef<string | null>(null);
  const bodyRef = React.useRef<HTMLDivElement | null>(null);
  const stickRef = React.useRef(true);
  const busyRef = React.useRef(false);

  const fetchLogs = React.useCallback(async (reset: boolean) => {
    if (busyRef.current) return;
    busyRef.current = true;
    setLoading(true);
    try {
      const params = new URLSearchParams({ lines: String(lineCount), level: "debug" });
      const after = reset ? null : cursorRef.current;
      if (after) params.set("after", after); else if (since) params.set("since", since);
      const res = await fetch(`/api/logs?${params.toString()}`, { cache: "no-store", signal: AbortSignal.timeout(10_000) });
      const data = (await res.json().catch(() => undefined)) as LogsResponse | undefined;
      if (!res.ok || !data) throw new Error(`HTTP ${res.status}`);
      if (data.error) throw new Error(data.error);
      const incoming = responseRows(data).map(toEvent);
      // Servers without cursors resend the whole window: replace instead of append.
      const incremental = Boolean(after) && typeof data.cursor === "string";
      setEvents((previous) => (incremental ? mergeEvents(previous, incoming, KEEP_EVENTS) : incoming.slice(-KEEP_EVENTS)));
      cursorRef.current = typeof data.cursor === "string" ? data.cursor : null;
      setAt(data.at);
      setError("");
    } catch (cause) {
      setError(cause instanceof Error ? `Логи недоступны: ${cause.message}` : "Логи недоступны.");
    } finally {
      busyRef.current = false;
      setLoading(false);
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
  const patterns = React.useMemo(() => (view === "summary" ? summarizePatterns(events.filter((e) => filter.levels.has(e.level)), filter.muted) : []), [events, filter.levels, filter.muted, view]);
  const { visible, hidden } = tailWindow(filtered, limit);
  const mutedCount = React.useMemo(() => events.filter((e) => filter.muted.has(e.template)).length, [events, filter.muted]);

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
    <section className="logs-console" aria-label="Логи herder">
      <header className="logs-console-header">
        <div>
          <h1>Логи</h1>
          <p>Журнал службы agent-herder, дозагрузка раз в 4 секунды. Уровень определяется по тексту: служба пишет всё как INFO.</p>
        </div>
        <div className="logs-console-controls">
          <label>Период<select value={since} onChange={(e) => setSince(e.target.value)}>{SINCE_OPTIONS.map((o) => <option key={o.label} value={o.value}>{o.label}</option>)}</select></label>
          <label>Первая загрузка<select value={lineCount} onChange={(e) => setLineCount(Number(e.target.value))}>{LINE_OPTIONS.map((n) => <option key={n} value={n}>{n} строк</option>)}</select></label>
          <label>Компонент<select value={filter.component} onChange={(e) => update({ component: e.target.value })}>
            <option value="">все</option>
            {facets.components.map((f) => <option key={f.value} value={f.value}>{f.value} ({f.count})</option>)}
          </select></label>
          <label>Сессия / владелец<select value={filter.session} onChange={(e) => update({ session: e.target.value })}>
            <option value="">все</option>
            {facets.sessions.slice(0, 200).map((f) => <option key={f.value} value={f.value}>{f.value} ({f.count})</option>)}
          </select></label>
          <label>Поиск<input type="search" placeholder="429, chatgpt, failed…" value={filter.text} onChange={(e) => update({ text: e.target.value })} /></label>
          <button className="quiet-button" aria-pressed={paused} onClick={() => setPaused((p) => !p)}>{paused ? "Продолжить" : "Пауза"}</button>
          <button className="quiet-button" disabled={loading} onClick={() => void fetchLogs(false)}>{loading ? "…" : "Обновить"}</button>
        </div>
      </header>
      <div className="logs-console-bar">
        <div className="log-level-chips" role="group" aria-label="Уровни">
          {LOG_LEVELS.map((level) => (
            <button key={level} className={`log-chip ${levelClass(level)}`} aria-pressed={filter.levels.has(level)} onClick={() => update({ levels: toggle(filter.levels, level) })}>
              {LEVEL_LABELS[level]} <b>{facets.levels[level]}</b>
            </button>
          ))}
        </div>
        <div className="log-view-tabs" role="tablist">
          <button role="tab" aria-selected={view === "feed"} onClick={() => setView("feed")}>Лента</button>
          <button role="tab" aria-selected={view === "summary"} onClick={() => setView("summary")}>Сводка повторов</button>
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
          {visible.length === 0 && !loading && <div className="log-empty">Нет записей под эти фильтры.</div>}
          {visible.map((event) => <LogEventRow key={event.id} event={event} onSession={onSession} onMute={onMute} onPattern={onPattern} />)}
        </div>
      ) : (
        <div className="logs-console-body logs-summary">
          <table>
            <thead><tr><th>Раз</th><th>Уровень</th><th>Компонент</th><th>Пример</th><th>Последний</th><th /></tr></thead>
            <tbody>
              {patterns.slice(0, 200).map((p) => (
                <tr key={p.template} className={p.muted ? "log-pattern-muted" : undefined}>
                  <td className="log-count">{p.count}</td>
                  <td><span className={levelClass(p.level)}>{p.level}</span></td>
                  <td className="log-component">{p.component}</td>
                  <td className="log-pattern-sample" title={p.sample}>{p.sample}</td>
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
        <span>{paused ? "пауза" : "live"}</span>
      </footer>
    </section>
  );
}
