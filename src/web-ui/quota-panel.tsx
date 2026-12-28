// Панель «Линза квоты»: окна Codex, расход по моделям и ключам, история основного окна.
// Включается на сервере; когда панель выключена, ручки отдают enabled:false.
import React from "react";
export type ActivitySource={harness:'codex'|'opencode'|'zcode';state:'ready'|'unavailable'|'partial'|'pending';reason?:string;sessions:number;files?:number;revision?:string};
export type ActivityProgress={processed:number;total:number;harness:'codex'|'opencode'|'zcode'};

export type DistributionSummary = {
  count: number;
  percentilesSec: { p50: number; p75: number; p90: number; p95: number; p99: number };
  coverage: Array<{ seconds: number; count: number; percent: number }>;
  histogram: Array<{ label: string; minSec: number; maxSec?: number; count: number; percent: number }>;
};


export type NumericSummary = {
  count: number; mean: number; median: number; p75: number; p90: number; p95: number; p99: number; min: number; max: number;
};
export type RankedCount = { name: string; count: number; percent: number };
export type SessionPortfolioStatistics = {
  observedSessions: number; tokenCoveragePercent: number; durationCoveragePercent: number; modelCoveragePercent: number;
  harnesses: RankedCount[]; models: RankedCount[]; tokens: NumericSummary; durationSec: NumericSummary;
  sessionsByDay: Array<{ day: string; count: number }>; caveat: string;
};
export type CodexDeepStatistics = {
  sessions: number; tokenCoveragePercent: number; modelCoveragePercent: number; durationCoveragePercent: number;
  tokens: NumericSummary; durationSec: NumericSummary; models: RankedCount[]; sessionsByDay: Array<{ day: string; count: number }>;
};

export type AgentActivityStatistics = {
  schemaVersion: 2;
  generatedAt: string;
  windowDays: number;
  source: {
    harness: "mixed";
    sessionRoot: string;
    writeSignal: "apply_patch";
    confidence: "high" | "medium";
    caveat: string;
    caveatRu: string;
    harnesses: Array<{ harness: string; state: "ready" | "unavailable" | "partial" | "pending"; reason?: string }>;
  };
  sample: {
    sessionFiles: number;
    sessionsWithPatches: number;
    toolCalls: number;
    toolIntervals: number;
    patchCalls: number;
    pathWriteEvents: number;
    sameFileSeries: number;
    repeatedFileSeries: number;
  };
  activityGaps: DistributionSummary;
  sameFileRevisits: DistributionSummary;
  sameDirectoryRevisits: DistributionSummary;
  recommendation: {
    inactivityLeaseSec: number;
    basis: string;
    sameFileCoverageAtLeasePercent: number;
  };
  codexDeep: CodexDeepStatistics;
  deep: CodexDeepStatistics;
  byHarness: Array<{
    harness: "codex" | "opencode" | "zcode";
    sample: AgentActivityStatistics["sample"];
    deep: CodexDeepStatistics;
    activityGaps: DistributionSummary;
    sameFileRevisits: DistributionSummary;
    sameDirectoryRevisits: DistributionSummary;
    source: ActivitySource;
  }>;
  refreshing?: boolean;
  refreshError?: string;
  progress?: ActivityProgress;
  portfolio?: SessionPortfolioStatistics;
};

type Summary = { model: string; provider: string; calls: number; tokens: number; keys: number; errors: number };
type KeySummary = { key: string; calls: number; tokens: number };
type Row = { timestamp: string; provider: string; model: string; api_key_name: string | null; status: number; tokens: number; request_type: string; path: string };
type CodexCard = { primary_used?: number; secondary_used?: number; limit_reached?: boolean; plan?: string; email?: string; primary_reset_s?: number; error?: string };
type TimelinePoint = { ts: number; quota?: { primary?: number; secondary?: number; limit_reached?: boolean; reset_s?: number }; deltas?: { key: string; model: string; calls: number; tokens: number }[] };
type Forecast = {
  available?: boolean; reason?: string; pairs?: number; sigma_min?: number;
  current_primary?: number; rate_primary_per_min?: number; exhausted?: boolean; eta_primary_min?: number | null;
  current_secondary?: number | null; rate_secondary_per_min?: number; eta_secondary_min?: number | null;
};

const LOAD_ERROR_TEXT = "Не удалось загрузить данные квоты.";

const fmtEta = (minutes: number | null | undefined): string => {
  if (minutes == null || !Number.isFinite(minutes)) return "—";
  if (minutes < 1) return "меньше минуты";
  if (minutes < 90) return `~${Math.round(minutes)} мин`;
  if (minutes < 48 * 60) return `~${(minutes / 60).toFixed(1)} ч`;
  return `~${(minutes / 1440).toFixed(1)} дн`;
};

const fmt = (value: unknown) => Number(value ?? 0).toLocaleString("ru-RU");

const pluralRu = (count: number, one: string, few: string, many: string): string => {
  const mod100 = Math.abs(count) % 100;
  const mod10 = mod100 % 10;
  if (mod100 > 10 && mod100 < 20) return many;
  if (mod10 >= 2 && mod10 <= 4) return few;
  if (mod10 === 1) return one;
  return many;
};

const tokensRu = (count: number): string => `${fmt(count)} ${pluralRu(count, "токен", "токена", "токенов")}`;
const callsRu = (count: number): string => `${fmt(count)} ${pluralRu(count, "вызов", "вызова", "вызовов")}`;

const clockRu = (ts: number): string =>
  new Date(ts < 1e12 ? ts * 1000 : ts).toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit" });

const timestampRu = (iso: string): string => {
  const time = Date.parse(iso);
  if (!Number.isFinite(time)) return "";
  return new Date(time).toLocaleString("ru-RU", { day: "2-digit", month: "2-digit", hour: "2-digit", minute: "2-digit" });
};

const shortPath = (path: string): string => {
  const withoutQuery = (path || "").split("?")[0] ?? "";
  const segments = withoutQuery.split("/").filter(Boolean);
  return segments[segments.length - 1] || withoutQuery || "/";
};

const statusLabelRu = (status: number): string => (status >= 400 ? "ошибка" : "ок");

async function getJson<T>(path: string): Promise<T> {
  const response = await fetch(path);
  return response.json() as Promise<T>;
}

function Bar({ percent }: { percent?: number }) {
  const value = percent ?? 0;
  const color = value >= 90 ? "#e94b4b" : value >= 60 ? "#e6a23c" : "#67c23a";
  return (
    <div className="qp-bar">
      <div className="qp-bar-fill" style={{ width: `${value}%`, background: color }} />
    </div>
  );
}

export function QuotaPanel() {
  const [codex, setCodex] = React.useState<CodexCard | null>(null);
  const [summary, setSummary] = React.useState<Summary[]>([]);
  const [keys, setKeys] = React.useState<KeySummary[]>([]);
  const [rows, setRows] = React.useState<Row[]>([]);
  const [timeline, setTimeline] = React.useState<TimelinePoint[]>([]);
  const [forecastData, setForecastData] = React.useState<Forecast | null>(null);
  const [model, setModel] = React.useState<string | null>(null);
  const [keyFilter, setKeyFilter] = React.useState<string | null>(null);
  const [days, setDays] = React.useState(7);
  const [enabled, setEnabled] = React.useState(true);
  const [error, setError] = React.useState("");
  const [loading, setLoading] = React.useState(true);
  const [hasLoaded, setHasLoaded] = React.useState(false);

  const load = React.useCallback(async () => {
    setLoading(true);
    try {
      const params = new URLSearchParams({ days: String(days) });
      if (model) params.set("model", model);
      if (keyFilter) params.set("key", keyFilter);
      const status = await getJson<{ enabled?: boolean }>("/api/quota-lens/status");
      if (status.enabled === false) { setEnabled(false); setError(""); return; }
      setEnabled(true);
      const [summaryData, keyData, rowData, codexData, timelineData, forecastRaw] = await Promise.all([
        getJson<Summary[]>(`/api/quota-lens/summary?${params}`),
        getJson<KeySummary[]>(`/api/quota-lens/keys?days=${days}`),
        getJson<Row[]>(`/api/quota-lens/rows?${params}`),
        getJson<CodexCard>("/api/quota-lens/codex"),
        getJson<TimelinePoint[]>("/api/quota-lens/timeline?limit=120"),
        getJson<Forecast>("/api/quota-lens/forecast").catch(() => null),
      ]);
      if (!Array.isArray(summaryData)) { setError(String((summaryData as any)?.error ?? "")); return; }
      setError("");
      setSummary(summaryData);
      setKeys(Array.isArray(keyData) ? keyData : []);
      setRows(Array.isArray(rowData) ? rowData : []);
      setCodex(codexData);
      setTimeline(Array.isArray(timelineData) ? timelineData : []);
      setForecastData(forecastRaw);
      setHasLoaded(true);
    } catch (loadError) {
      setError(String((loadError as Error).message ?? ""));
    } finally { setLoading(false); }
  }, [days, model, keyFilter]);

  React.useEffect(() => { void load(); }, [load]);
  React.useEffect(() => {
    const timer = setInterval(() => { void load(); }, 300_000);
    return () => clearInterval(timer);
  }, [load]);

  if (!enabled) {
    return (
      <div className="chat-scroll qp-page qp-disabled">
        <p>Линза квоты отключена.</p>
        <p className="qp-muted qp-disabled-note">Статистика расхода моделей появится после включения панели на сервере.</p>
      </div>
    );
  }

  if (loading && !hasLoaded) return <div className="chat-scroll qp-page"><h3 className="qp-title">Общая квота · все сессии</h3><p role="status">Загружаю квоты и расход моделей…</p></div>;

  const measuredTimeline = timeline.filter((point) => typeof point.quota?.primary === "number" && Number.isFinite(point.quota.primary));
  const width = 560, height = 60, points = measuredTimeline.length;
  const sparkPoints = measuredTimeline.map((point, index) => {
    const x = points > 1 ? index * (width / (points - 1)) : 0;
    const primary = point.quota?.primary ?? 0;
    const y = height - 4 - (primary * (height - 8)) / 100;
    return { x, y, primary, ts: point.ts };
  });
  const spark = sparkPoints.map((point) => `${point.x.toFixed(1)},${point.y.toFixed(1)}`).join(" ");
  const latest = measuredTimeline[points - 1];

  return (
    <div className="chat-scroll qp-page">
      <h2>Общая квота · все сессии</h2>
      <p className="qp-muted">Данные аккаунта Codex и расход моделей на этой машине. Длительность окон задаёт провайдер.</p>
      {loading && <p role="status">Обновляю данные квоты…</p>}
      {error ? (
        <div className="qp-error-block" role="alert">
          <span>{LOAD_ERROR_TEXT}</span>
          {error ? <small className="qp-muted">Причина: {error}</small> : null}
          <button className="quiet-button qp-retry" onClick={() => void load()}>Повторить</button>
        </div>
      ) : null}

      <h3 className="qp-title qp-title-first">Окно Codex</h3>
      {codex ? (
        <div className="qp-codex-card">
          <div><b>{codex.plan || "—"}</b> <small className="qp-muted">{codex.email || ""}</small></div>
          <div className="qp-meter">
            <div className="qp-meter-head"><span>Основное окно</span><b>{codex.primary_used ?? "?"} %</b></div>
            <Bar percent={codex.primary_used} />
          </div>
          <div className="qp-meter">
            <div className="qp-meter-head"><span>Дополнительное окно</span><b>{codex.secondary_used ?? "?"} %</b></div>
            <Bar percent={codex.secondary_used} />
          </div>
          <small>
            {codex.limit_reached ? <b className="qp-limit-note">Лимит достигнут · </b> : null}
            {codex.primary_reset_s ? `сброс основного окна ${fmtEta(codex.primary_reset_s / 60)}` : ""}
          </small>
        </div>
      ) : <p><small className="qp-muted">Нет данных</small></p>}

      {forecastData ? (
        forecastData.available ? (
          <div className="qp-forecast">
            {forecastData.exhausted
              ? <b className="qp-forecast-bad">Окно исчерпано</b>
              : forecastData.eta_primary_min != null
                ? <>Основное окно закончится <b>{fmtEta(forecastData.eta_primary_min)}</b> при темпе {((forecastData.rate_primary_per_min ?? 0) * 5).toLocaleString("ru-RU")} % за 5 минут</>
                : <>Расход не обнаружен — прогноза нет</>}
            {forecastData.eta_secondary_min != null && !forecastData.exhausted
              ? <> · дополнительное окно закончится {fmtEta(forecastData.eta_secondary_min)}</>
              : null}
            <small className="qp-muted"> · точность: σ={forecastData.sigma_min} мин, пар {fmt(forecastData.pairs)}</small>
          </div>
        ) : (
          <div className="qp-forecast qp-muted">Прогноз недоступен: {forecastData.reason || "недостаточно данных"}</div>
        )
      ) : null}

      <h3 className="qp-title">История основного окна (шаг 5 минут)</h3>
      {points > 0 ? (
        <div className="qp-spark-block">
          <svg className="qp-spark" width={width} height={height} role="img" aria-label="Заполнение основного окна, проценты">
            <polyline points={spark} fill="none" stroke="#e94b4b" strokeWidth="2" />
            <line x1={0} y1={height - 4 - (90 * (height - 8)) / 100} x2={width} y2={height - 4 - (90 * (height - 8)) / 100} stroke="#e6a23c" strokeDasharray="4" />
            {sparkPoints.map((point, index) => (
              <circle key={index} cx={point.x.toFixed(1)} cy={point.y.toFixed(1)} r="3" fill="#e94b4b">
                <title>{`${clockRu(point.ts)} · ${fmt(point.primary)} %`}</title>
              </circle>
            ))}
          </svg>
          <div className="qp-spark-caption">
            <span>{sparkPoints.length ? clockRu(sparkPoints[0]!.ts) : ""}</span>
            <span>{sparkPoints.length ? clockRu(sparkPoints[sparkPoints.length - 1]!.ts) : ""}</span>
          </div>
          {latest?.deltas?.length ? (
            <div className="qp-deltas">
              Изменения за последний шаг: {latest.deltas.map((delta) => `${delta.model} (${delta.key}): ${tokensRu(delta.tokens)} / ${callsRu(delta.calls)}`).join("; ")}
            </div>
          ) : null}
        </div>
      ) : <p><small className="qp-muted">Подтверждённых замеров пока нет</small></p>}

      <h3 className="qp-title">
        Модели
        <select className="qp-days" disabled={loading} value={days} aria-label="Период статистики" onChange={(event) => { setDays(Number(event.target.value)); }}>
          <option value={1}>1 день</option>
          <option value={7}>7 дней</option>
          <option value={30}>30 дней</option>
        </select>
        <small className="qp-muted qp-hint">нажмите на модель, чтобы показать только её вызовы</small>
      </h3>
      <div className="qp-chip-row">
        {summary.map((item) => (
          <button
            key={`${item.provider}/${item.model}`}
            className={`quiet-button ${model === item.model ? "selected-icon" : ""}`}
            title="Показать вызовы этой модели"
            onClick={() => setModel(model === item.model ? null : item.model)}
          >
            {item.model} · {tokensRu(item.tokens)} / {callsRu(item.calls)}
          </button>
        ))}
      </div>

      {keys.length ? (
        <>
          <h3 className="qp-title">Ключи</h3>
          <div className="qp-chip-row">
            {keys.map((item) => (
              <button
                key={item.key}
                className={`quiet-button ${keyFilter === item.key ? "selected-icon" : ""}`}
                title="Показать вызовы с этим ключом"
                onClick={() => setKeyFilter(keyFilter === item.key ? null : item.key)}
              >
                {item.key} · {tokensRu(item.tokens)}
              </button>
            ))}
          </div>
        </>
      ) : null}

      <h3 className="qp-title">Вызовы {model ? `· ${model}` : ""}{keyFilter ? ` · ${keyFilter}` : ""}</h3>
      <table className="qp-table">
        <thead>
          <tr>{["Время", "Модель", "Провайдер", "Ключ", "Статус", "Токены", "Тип", "Путь"].map((header) => <th key={header}>{header}</th>)}</tr>
        </thead>
        <tbody>
          {rows.map((row, index) => (
            <tr key={index}>
              <td>{timestampRu(row.timestamp || "")}</td>
              <td>{row.model}</td>
              <td>{row.provider}</td>
              <td>{row.api_key_name || "(внутренний)"}</td>
              <td className={row.status >= 400 ? "qp-status-error" : undefined}>{row.status} · {statusLabelRu(row.status)}</td>
              <td>{fmt(row.tokens)}</td>
              <td>{row.request_type || ""}</td>
              <td title={row.path || undefined}>{shortPath(row.path)}</td>
            </tr>
          ))}
          {!rows.length && <tr><td className="qp-empty" colSpan={8}>Нет записей</td></tr>}
        </tbody>
      </table>
    </div>
  );
}

type StatisticsApi = <T>(path: string, init?: RequestInit) => Promise<T>;

export function statisticsRetryDelay(error: unknown, force: boolean, aborted: boolean, attempt: number): number | undefined {
  if (force || aborted || attempt >= 2 || !((error instanceof TypeError) || (error instanceof DOMException && ["TimeoutError","NetworkError"].includes(error.name)))) return undefined;
  return (attempt + 1) * 1000;
}

/** Keep the selected statistics request, its poll and cancellation in the statistics owner. */
export function useStatistics(api: StatisticsApi, showStatistics: boolean) {
  const [statistics, setStatistics] = React.useState<AgentActivityStatistics>();
  const [statisticsLoading, setStatisticsLoading] = React.useState(false);
  const [statisticsError, setStatisticsError] = React.useState<string>();
  const [statisticsDays, setStatisticsDays] = React.useState(30);
  const statisticsRequest = React.useRef<AbortController | undefined>(undefined);
  React.useEffect(() => () => statisticsRequest.current?.abort(), []);
  React.useEffect(() => { if (!showStatistics) statisticsRequest.current?.abort(); }, [showStatistics]);
  const loadStatistics = React.useCallback(async (days = statisticsDays, refresh = false) => {
    statisticsRequest.current?.abort();
    const controller = new AbortController();
    statisticsRequest.current = controller;
    setStatistics((previous) => previous?.windowDays === days ? previous : undefined);
    setStatisticsLoading(true); setStatisticsError(undefined);
    try {
      const get = async (force = false): Promise<AgentActivityStatistics> => {
        for (let attempt = 0; ; attempt++) {
          try { return await api<AgentActivityStatistics>(`/api/statistics/activity?days=${days}${force ? "&refresh=1" : ""}`, { signal: AbortSignal.any([controller.signal, AbortSignal.timeout(15_000)]) }); }
          catch (error) {
            const delay = statisticsRetryDelay(error, force, controller.signal.aborted, attempt);
            if (delay === undefined) throw error;
            await new Promise<void>(resolve => window.setTimeout(resolve, delay));
            controller.signal.throwIfAborted();
          }
        }
      };
      let result = await get(refresh);
      if (controller.signal.aborted) return;
      setStatistics(result);
      while (result.refreshing && !controller.signal.aborted) {
        await new Promise<void>((resolve) => {
          const done = () => { window.clearTimeout(timer); controller.signal.removeEventListener("abort", done); resolve(); };
          const timer = window.setTimeout(done, 1000);
          controller.signal.addEventListener("abort", done, { once: true });
        });
        if (controller.signal.aborted) return;
        result = await get();
        if (controller.signal.aborted) return;
        setStatistics(result);
      }
    } catch (error) { if (!controller.signal.aborted) setStatisticsError((error as Error).message); }
    finally { if (!controller.signal.aborted) setStatisticsLoading(false); }
  }, [api, statisticsDays]);
  React.useEffect(() => { if (showStatistics) void loadStatistics(statisticsDays); }, [showStatistics]);
  const changeStatisticsDays = (days: number) => { setStatisticsDays(days); void loadStatistics(days); };
  return {statistics, statisticsLoading, statisticsError, statisticsDays, loadStatistics, changeStatisticsDays};
}

const formatStatDuration = (seconds: number) => {
  if (!Number.isFinite(seconds)) return "—";
  if (seconds < 60) return `${seconds < 10 ? seconds.toFixed(1) : Math.round(seconds)} с`;
  if (seconds < 3600) return `${(seconds / 60).toFixed(seconds < 600 ? 1 : 0)} мин`;
  return `${(seconds / 3600).toFixed(1)} ч`;
};
const formatStatCount = (value: number) => new Intl.NumberFormat(undefined, { notation: value >= 10_000 ? "compact" : "standard", maximumFractionDigits: 1 }).format(value);
const formatPercent = (value: number) => `${value.toFixed(value >= 10 ? 0 : 1)}%`;
const coverageFor = (distribution: DistributionSummary, seconds: number) => distribution.coverage.find((item) => item.seconds === seconds)?.percent || 0;

export function StatisticsView({ statistics, loading, error, days, onDays, onRefresh }: {
  statistics?: AgentActivityStatistics; loading: boolean; error?: string; days: number; onDays: (days: number) => void; onRefresh: () => void;
}) {
  const [harness, setHarness] = React.useState("all");
  const harnessName = (name: string) => (({ codex: "Codex", opencode: "OpenCode", zcode: "ZCode" } as Record<string, string>)[name] || name);
  const ranges = <div className="statistics-range" role="group" aria-label="Период статистики">{[7, 30, 90].map((value) => <button className={days === value ? "active" : ""} aria-pressed={days === value} key={value} onClick={() => onDays(value)}>{value} дн.</button>)}</div>;
  if (!statistics || (statistics.refreshing && statistics.sample.sessionFiles === 0)) return <div className="statistics-loading">
    {ranges}{loading && <div className="session-loading-orbit"><span /><span /><span /></div>}
    <strong>{loading ? "Подготавливаю статистику агентов…" : "Статистика недоступна"}</strong>
    <small>{error || statistics?.refreshError || "Первый расчёт идёт в фоне. Повторные открытия используют кеш неизменившихся историй Codex, OpenCode и ZCode."}</small>
    {statistics?.progress && <small role="status">{harnessName(statistics.progress.harness)}: {statistics.progress.total > 1 ? `${formatStatCount(statistics.progress.processed)} из ${formatStatCount(statistics.progress.total)} сессий` : "читаю источник…"}</small>}
    {!loading && <button className="quiet-button" onClick={onRefresh}>Повторить</button>}
  </div>;
  const sources = statistics.byHarness || [];
  const selected = harness === "all" ? undefined : sources.find((item) => item.harness === harness);
  const data = selected || statistics;
  const thresholds = [30, 60, 120, 180, 300];
  const maxHistogram = Math.max(1, ...data.sameFileRevisits.histogram.map((item) => item.percent));
  const p = data.sameFileRevisits.percentilesSec;
  const ap = data.activityGaps.percentilesSec;
  const deep = selected?.deep || statistics.deep || statistics.codexDeep;
  const totalSessions = sources.reduce((sum, item) => sum + item.deep.sessions, 0);
  const topHarnessMax = Math.max(1, ...sources.map((item) => item.deep.sessions));
  const topModelMax = Math.max(1, ...deep.models.slice(0, 8).map((item) => item.count));
  const dayMax = Math.max(1, ...(deep.sessionsByDay || []).map((item) => item.count));
  const leaseSec = ap.p95 > 0 ? Math.max(60, Math.min(180, Math.ceil(ap.p95 / 15) * 15)) : 60;
  return <div className="statistics-scroll"><div className="statistics-page">
    <div className="statistics-hero">
      <div><span className="eyebrow">АКТИВНОСТЬ АГЕНТОВ</span><h2>Статистика</h2><p>Общие показатели по сохранённым сессиям Codex, OpenCode и ZCode. Выберите среду, чтобы увидеть её вклад и покрытие данных.</p></div>
      <div className="statistics-controls">{ranges}<button className="quiet-button" disabled={loading} onClick={onRefresh}>{loading ? `Обновляю ${days} дн.…` : "Обновить"}</button></div>
     </div>
     <div className="statistics-controls" style={{ marginBottom: 14 }}><div className="statistics-range" role="group" aria-label="Среда статистики"><button className={harness === "all" ? "active" : ""} aria-pressed={harness === "all"} onClick={() => setHarness("all")}>Все среды</button>{sources.map((item) => <button key={item.harness} className={harness === item.harness ? "active" : ""} aria-pressed={harness === item.harness} onClick={() => setHarness(item.harness)}>{harnessName(item.harness)}</button>)}</div></div>
     {(error || statistics.refreshError) && <div className="statistics-warning">Последнее обновление не удалось: {error || statistics.refreshError}</div>}
     {loading && <div className="history-loading-banner" role="status"><span className="inline-loading-dot" /> Обновляю данные за {days} дней. Пока показан последний расчёт за {statistics.windowDays} дней.{statistics.progress && ` ${harnessName(statistics.progress.harness)}: ${formatStatCount(statistics.progress.processed)} из ${formatStatCount(statistics.progress.total)}.`}</div>}
     {sources.filter((item) => item.source.state !== "ready").map((item) => <div className="statistics-warning" key={item.harness}>{harnessName(item.harness)}: {item.source.state === "partial" ? "данные доступны частично" : "источник недоступен"}{item.source.reason ? `. ${item.source.reason}` : ""}</div>)}
    <div className="statistics-cards">
      <article><span>Выборка сессий</span><strong>{formatStatCount(deep.sessions)}</strong><small>{formatStatCount(data.sample.sessionsWithPatches)} с изменениями файлов · {statistics.windowDays} дн.</small></article>
      <article><span>События записи</span><strong>{formatStatCount(data.sample.pathWriteEvents)}</strong><small>{formatStatCount(data.sample.patchCalls)} серий изменений</small></article>
      <article><span>Возвраты к тому же файлу</span><strong>{formatStatCount(data.sameFileRevisits.count)}</strong><small>медиана {formatStatDuration(p.p50)} · p95 {formatStatDuration(p.p95)}</small></article>
      <article className="recommendation"><span>Рекомендуемый таймаут неактивности</span><strong>{data.activityGaps.count ? `~${formatStatDuration(leaseSec)}` : "Нет данных"}</strong><small>p95 активности инструментов {formatStatDuration(ap.p95)} · настройка не меняется автоматически</small></article>
    </div>

    <div className="statistics-grid landscape-grid">
      <section className="statistics-panel">
        <div className="statistics-panel-head"><div><span className="eyebrow">СМЕСЬ АГЕНТОВ</span><h3>Вклад каждой среды</h3></div><small>{formatStatCount(totalSessions)} сессий в сохранённых источниках</small></div>
        <div className="ranked-bars">{sources.map((item) => <div className="ranked-row" key={item.harness}><b>{harnessName(item.harness)}</b><div><span style={{ width: `${item.deep.sessions / topHarnessMax * 100}%` }} /></div><em>{formatStatCount(item.deep.sessions)} · {formatPercent(totalSessions ? item.deep.sessions / totalSessions * 100 : 0)}</em></div>)}</div>
      </section>
      <section className="statistics-panel">
        <div className="statistics-panel-head"><div><span className="eyebrow">ПОПУЛЯРНЫЕ МОДЕЛИ</span><h3>Самые используемые модели</h3></div><small>известны для {formatPercent(deep.modelCoveragePercent)} сессий выбранной среды</small></div>
        <div className="ranked-bars model-bars">{deep.models.slice(0, 8).map((item) => <div className="ranked-row" key={item.name}><b title={item.name}>{item.name}</b><div><span style={{ width: `${item.count / topModelMax * 100}%` }} /></div><em>{formatStatCount(item.count)}</em></div>)}</div>
      </section>
    </div>

    <div className="statistics-cards session-metric-cards">
      <article><span>Длительность сессии</span><strong>{deep.durationSec.count ? formatStatDuration(deep.durationSec.median) : "Нет данных"}</strong><small>медиана · среднее {formatStatDuration(deep.durationSec.mean)} · p95 {formatStatDuration(deep.durationSec.p95)}</small></article>
      <article><span>Токены за сессию</span><strong>{deep.tokens.count ? formatStatCount(deep.tokens.median) : "Нет данных"}</strong><small>за всю сессию · среднее {formatStatCount(deep.tokens.mean)} · p95 {formatStatCount(deep.tokens.p95)}</small></article>
      <article><span>Покрытие токенами</span><strong>{formatPercent(deep.tokenCoveragePercent)}</strong><small>{formatStatCount(deep.tokens.count)} из {formatStatCount(deep.sessions)} сессий; неизвестные значения исключены</small></article>
      <article><span>Покрытие длительностью</span><strong>{formatPercent(deep.durationCoveragePercent)}</strong><small>{formatStatCount(deep.durationSec.count)} сессий с известным временем начала и окончания</small></article>
    </div>

    <section className="statistics-panel">
      <div className="statistics-panel-head"><div><span className="eyebrow">ОБЪЁМ СЕССИЙ</span><h3>Сессии по дням последней активности</h3></div><small>{selected ? harnessName(selected.harness) : "Все среды"} · {statistics.windowDays} дн.</small></div>
      <div className="daily-chart">{deep.sessionsByDay.map((item) => <div className="daily-column" key={item.day} title={`${item.day}: ${item.count} сессий`}><span style={{ height: `${Math.max(3, item.count / dayMax * 100)}%` }} /><b>{item.day.slice(5)}</b></div>)}</div>
    </section>

    <section className="statistics-panel">
      <div className="statistics-panel-head"><div><span className="eyebrow">ПОКРЫТИЕ ТАЙМАУТА</span><h3>Что реально покрывают разные таймауты</h3></div><small>Разрыв активности = следующее действие инструмента. Возврат к файлу = следующая запись в тот же путь.</small></div>
      <div className="coverage-legend"><span><i className="activity" />Следующая активность агента</span><span><i className="revisit" />Возврат к тому же файлу</span></div>
      <div className="coverage-chart">{thresholds.map((seconds) => { const activity = coverageFor(data.activityGaps, seconds); const revisit = coverageFor(data.sameFileRevisits, seconds); return <div className="coverage-row" key={seconds}><b>{formatStatDuration(seconds)}</b><div className="coverage-bars"><div className="coverage-bar activity" style={{ width: `${activity}%` }}><span>{activity.toFixed(1)}%</span></div><div className="coverage-bar revisit" style={{ width: `${revisit}%` }}><span>{revisit.toFixed(1)}%</span></div></div></div>; })}</div>
      <p className="statistics-explainer">Короткий таймаут может быть корректен, даже если агенты часто возвращаются к тому же файлу гораздо позже: резервации должны жить на сигналах активности сессии, а не только на повторных записях в этот файл.</p>
    </section>

    <div className="statistics-grid">
      <section className="statistics-panel">
        <div className="statistics-panel-head"><div><span className="eyebrow">ТОТ ЖЕ ФАЙЛ</span><h3>Распределение возвратов к записи</h3></div><small>{formatStatCount(data.sameFileRevisits.count)} интервалов</small></div>
        <div className="histogram">{data.sameFileRevisits.histogram.map((item) => <div className="histogram-column" key={item.label}><div className="histogram-value">{item.percent.toFixed(1)}%</div><div className="histogram-track"><span style={{ height: `${Math.max(3, item.percent / maxHistogram * 100)}%` }} /></div><b>{item.label}</b></div>)}</div>
      </section>
      <section className="statistics-panel">
        <div className="statistics-panel-head"><div><span className="eyebrow">ПЕРЦЕНТИЛИ</span><h3>Насколько длинными бывают паузы</h3></div></div>
        <div className="percentile-table"><div className="percentile-head"><span>Перцентиль</span><span>Любая активность</span><span>Тот же файл</span></div>{(["p50","p75","p90","p95","p99"] as const).map((key) => <div className="percentile-row" key={key}><b>{key.toUpperCase()}</b><span>{formatStatDuration(ap[key])}</span><span>{formatStatDuration(p[key])}</span></div>)}</div>
      </section>
    </div>

    <section className="statistics-panel statistics-method">
      <div><span className="eyebrow">МЕТОДИКА</span><h3>Что именно измеряется</h3></div>
      <p>{statistics.source.caveatRu || statistics.source.caveat}</p>
      <p>Сводка рассчитана по доступным сохранённым источникам на этом сервере. Данные других сред и отсутствующие истории не считаются нулевым расходом.</p>
      <div className="method-facts"><span><b>{formatStatCount(data.sample.toolCalls)}</b> вызовов инструментов</span><span><b>{formatStatCount(data.activityGaps.count)}</b> интервалов активности</span><span><b>{formatStatCount(data.sample.repeatedFileSeries)}</b> многократно правленных файлов</span><span><b>{new Date(statistics.generatedAt).toLocaleTimeString()}</b> сформировано</span></div>
    </section>
  </div></div>;
}


type Amount = { calls: number; subagentCalls: number; apiUsd: number; unpriced: boolean };
type Branch = { session: string; parent?: string; models: Record<string, Amount> };
type Job = { root: string; line: string; apiUsd: number; branches: Branch[] };
type Report = { jobs: Job[]; issues: string[] };
const target = { minHeight: 44, minWidth: 44, cursor: "pointer", whiteSpace: "normal" } as const;

export function JobCosts({ request }: { request: <T>(path: string) => Promise<T> }) {
  const [days, setDays] = React.useState(1);
  const [refresh, reload] = React.useReducer((n: number) => n + 1, 0);
  const [report, setReport] = React.useState<Report | null>();
  React.useEffect(() => {
    let active = true;
    setReport(undefined);
    request<Report>(`/api/job-costs?cost_days=${days}`).then(data => {
      if (active) setReport(data?.jobs ? data : null);
    }).catch(() => { if (active) setReport(null); });
    return () => { active = false; };
  }, [days, refresh, request]);
  return <CostSection days={days} setDays={setDays} reload={reload} report={report} />;
}

export function CostSection({ days, setDays, reload, report }: {
  days: number; setDays: (days: number) => void; reload: () => void; report?: Report | null;
}) {
  return <section style={{ minWidth: 0, maxWidth: "100%", overflowWrap: "anywhere", overflowY: "auto", flex: "0 1 auto", padding: 12, boxSizing: "border-box" }}>
    <h2>Сколько стоили дела</h2>
    {[1, 7].map(n => <button key={n} style={target} aria-pressed={days === n} onClick={() => setDays(n)}>{n === 1 ? "Сегодня" : "7 дней"}</button>)}
    <button style={target} onClick={reload}>Обновить</button>
    <div role="status">{report === undefined ? "Считаем…" : !report ? "Расходы недоступны" : report.jobs.length ? "По тарифам API · UTC" : "Нет данных за период"}</div>
    {report?.issues.length ? <small>{report.issues.join(" · ")}</small> : null}
    {report?.jobs.map(job => <details key={job.root}>
      <summary style={target}>${job.apiUsd.toFixed(4)} · {job.line}</summary>
      {job.branches.map(b => <div key={b.session} style={{ padding: "6px 12px" }}>
        <strong>{b.parent ? `${b.parent} → ` : ""}{b.session}</strong>
        {Object.entries(b.models).map(([model, a]) => <div key={model}>{model} · {a.unpriced ? "нет цены" : `$${a.apiUsd.toFixed(4)}`} · вызовов: {a.calls - a.subagentCalls}, у подагентов: {a.subagentCalls}</div>)}
      </div>)}
    </details>)}
  </section>;
}
