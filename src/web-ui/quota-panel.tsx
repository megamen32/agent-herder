// Панель «Линза квоты»: окна Codex, расход по моделям и ключам, история основного окна.
// Включается на сервере; когда панель выключена, ручки отдают enabled:false.
import React from "react";
export type ActivitySource={harness:'codex'|'opencode'|'zcode';state:'ready'|'unavailable'|'partial'|'pending';reason?:string};
export type ActivityProgress={processed:number;total:number;harness:'codex'|'opencode'|'zcode'};

export type DistributionSummary = {
  count: number;
  percentilesSec: { p50: number; p75: number; p90: number; p95: number; p99: number };
  coverage: Array<{ seconds: number; percent: number }>;
  histogram: Array<{ label: string; percent: number }>;
};
export type NumericSummary = { count: number; mean: number; median: number; p95: number };
type ActivitySample = {
  sessionFiles: number; sessionsWithPatches: number; toolCalls: number; patchCalls: number; pathWriteEvents: number; repeatedFileSeries: number;
};
type SessionTotals = {
  sessions: number; tokenCoveragePercent: number; modelCoveragePercent: number; durationCoveragePercent: number;
  tokens: NumericSummary; durationSec: NumericSummary; models: Array<{ name: string; count: number }>; sessionsByDay: Array<{ day: string; count: number }>;
};
type ActivityNumbers = { sample: ActivitySample; activityGaps: DistributionSummary; sameFileRevisits: DistributionSummary; deep: SessionTotals };

/** The answer of /api/statistics/activity, counted in crates/herder/src/adapters/activity_statistics. */
export type AgentActivityStatistics = ActivityNumbers & {
  schemaVersion: 3;
  generatedAt: string;
  windowDays: number;
  source: { caveatRu: string };
  recommendation: { inactivityLeaseSec: number };
  byHarness: Array<ActivityNumbers & { harness: ActivitySource["harness"]; source: ActivitySource }>;
  refreshing?: boolean;
  refreshError?: string;
  progress?: ActivityProgress;
};

type Summary = { model: string; provider: string; calls: number; tokens: number; keys: number; errors: number };
type KeySummary = { key: string; calls: number; tokens: number };
type Row = { timestamp: string; provider: string; model: string; api_key_name: string | null; status: number; tokens: number; request_type: string; path: string };
type CodexCard = { primary_used?: number; secondary_used?: number; primary_window_seconds?: number; secondary_window_seconds?: number; limit_reached?: boolean; plan?: string; email?: string; primary_reset_s?: number; secondary_reset_s?: number; error?: string };
export type QuotaSubscription = { name: string; plan?: string; windows: Array<{ name: string; remaining: number; resetAt?: number }> };
export type ModelLimitRate = {
  account?: string;
  model: string;
  dollarsPerPercent: number;
  tokensPerPercent?: number;
  level?: "good" | "rough" | "none";
  accuracy?: "точно" | "примерно" | "по цене" | "данных пока мало" | string;
  steps?: number;
  period?: string;
  outsideUse?: number;
};
export type ModelLimitAccount = { name: string; rates: ModelLimitRate[] };

export function modelLimitRows(rates: ModelLimitRate[]): ModelLimitRate[] {
  return [...rates].sort((a, b) => a.dollarsPerPercent - b.dollarsPerPercent || a.model.localeCompare(b.model));
}

const millionRu = (value: number): string => {
  if (!Number.isFinite(value)) return "—";
  const millions = value / 1_000_000;
  return `${millions.toLocaleString("ru-RU", { maximumFractionDigits: 1 })} млн`;
};

export function ModelLimitSection({ accounts }: { accounts: ModelLimitAccount[] }) {
  if (!accounts.length) return null;
  return <section className="card qp-model-limits">
    <h2 className="section-title">Сколько лимита берёт модель</h2>
    {accounts.map(account => <div className="qp-model-limit-account" key={account.name}>
      <h3 className="qp-title">{account.name}</h3>
      {modelLimitRows(account.rates).map(rate => <div className="qp-model-limit-row" key={`${account.name}/${rate.model}`}>
        <div className="row-top"><strong>{rate.model}</strong><span className="qp-muted">{rate.accuracy || "данных пока мало"}</span></div>
        <p>1 % недели = {millionRu(rate.tokensPerPercent || 0)} токенов · ${rate.dollarsPerPercent.toLocaleString("ru-RU", { maximumFractionDigits: 2 })}</p>
        {rate.outsideUse && rate.outsideUse > 0 ? <small className="qp-muted">Часть лимита тратится мимо пастуха (около {Math.round(rate.outsideUse)} %), поэтому цифра примерная.</small> : null}
        {(rate.steps != null || rate.period) && <small className="qp-muted">{rate.period || "Период неизвестен"}{rate.steps != null ? ` · ${rate.steps} шагов` : ""}</small>}
      </div>)}
    </div>)}
  </section>;
}
export function subscriptionWindows(rows: QuotaSubscription[]): QuotaSubscription[] {
  return rows.filter(row => row.windows.length > 0);
}
export function codexWindowLabel(seconds?: number): string {
  return seconds != null && seconds >= 24 * 60 * 60 ? "На этой неделе" : "В коротком окне";
}
export function summarizeCostIssues(issues: string[]): { repeated: number; other: string[] } {
  const repeated = issues.filter(issue => issue.startsWith("Codex rollout missing")).length;
  return { repeated, other: issues.filter(issue => !issue.startsWith("Codex rollout missing")) };
}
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
  const color = value >= 70 ? "var(--status-error)" : value >= 40 ? "var(--status-waiting)" : "var(--status-done)";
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
  const [modelLimitAccounts, setModelLimitAccounts] = React.useState<ModelLimitAccount[]>([]);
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
      const [summaryData, keyData, rowData, codexData, timelineData, forecastRaw, modelRatesRaw] = await Promise.all([
        getJson<Summary[]>(`/api/quota-lens/summary?${params}`),
        getJson<KeySummary[]>(`/api/quota-lens/keys?days=${days}`),
        getJson<Row[]>(`/api/quota-lens/rows?${params}`),
        getJson<CodexCard>("/api/quota-lens/codex"),
        getJson<TimelinePoint[]>("/api/quota-lens/timeline?limit=120"),
        getJson<Forecast>("/api/quota-lens/forecast").catch(() => null),
        getJson<ModelLimitAccount[]>("/api/quota-lens/model-rates").catch(() => []),
      ]);
      if (!Array.isArray(summaryData)) { setError(String((summaryData as any)?.error ?? "")); return; }
      setError("");
      setSummary(summaryData);
      setKeys(Array.isArray(keyData) ? keyData : []);
      setRows(Array.isArray(rowData) ? rowData : []);
      setCodex(codexData);
      setTimeline(Array.isArray(timelineData) ? timelineData : []);
      setForecastData(forecastRaw);
      setModelLimitAccounts(Array.isArray(modelRatesRaw) ? modelRatesRaw : []);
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
      {loading && <p role="status">Обновляю данные квоты…</p>}
      {error ? (
        <div className="qp-error-block" role="alert">
          <span>{LOAD_ERROR_TEXT}</span>
          {error ? <small className="qp-muted">Причина: {error}</small> : null}
          <button className="quiet-button qp-retry" onClick={() => void load()}>Повторить</button>
        </div>
      ) : null}

      <section className="card qp-subscriptions"><h2 className="section-title">Сколько осталось</h2>
      {subscriptionWindows(codex ? [{ name: "Codex", plan: codex.plan, windows: [
        ...(codex.primary_used == null ? [] : [{ name: codexWindowLabel(codex.primary_window_seconds), remaining: Math.max(0, 100 - codex.primary_used), resetAt: codex.primary_reset_s ? Date.now() + codex.primary_reset_s * 1000 : undefined }]),
        ...(codex.secondary_used == null ? [] : [{ name: codexWindowLabel(codex.secondary_window_seconds), remaining: Math.max(0, 100 - codex.secondary_used), resetAt: codex.secondary_reset_s ? Date.now() + codex.secondary_reset_s * 1000 : undefined }]),
      ] }] : []).map(subscription => <div className="qp-subscription" key={subscription.name}>
        <div className="row-top"><strong>{subscription.name}</strong>{subscription.plan && <span className="qp-muted">{subscription.plan}</span>}</div>
        {subscription.windows.map(window => <div className="qp-meter" key={window.name}><div className="qp-meter-head"><span>{window.name}</span><b>{window.remaining}% осталось</b></div><Bar percent={100-window.remaining}/>{window.resetAt && <small>Обновится {new Date(window.resetAt).toLocaleString("ru-RU", {hour:"2-digit",minute:"2-digit"})}</small>}</div>)}
      </div>)}
      {codex ? (
        <small className="qp-muted">{codex.email || ""}</small>
      ) : <p className="qp-muted">Codex · остаток пока неизвестен</p>}
      </section>

      <ModelLimitSection accounts={modelLimitAccounts} />

      <details className="qp-details"><summary>История лимита и прогноз</summary><h3 className="qp-title">История основного окна (шаг 5 минут)</h3>
      {forecastData?.available && <p className="qp-forecast">{forecastData.exhausted ? "Окно исчерпано" : forecastData.eta_primary_min != null ? <>Основное окно закончится примерно через {fmtEta(forecastData.eta_primary_min)}</> : "Расход не обнаружен"}</p>}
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
      ) : <p><small className="qp-muted">Подтверждённых замеров пока нет</small></p>}</details>

      <details className="qp-details"><summary>Подробности расходов</summary><h3 className="qp-title">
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
      </details>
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

const commaRu = (value: number, digits: number) => value.toLocaleString("ru-RU", { maximumFractionDigits: digits });
export const statNumberRu = (value: number) => new Intl.NumberFormat("ru-RU", { notation: value >= 10_000 ? "compact" : "standard", maximumFractionDigits: 1 }).format(value);
export const statPercentRu = (value: number) => `${commaRu(value, 1)}\u00a0%`;
export function statDurationRu(seconds: number): string {
  if (!Number.isFinite(seconds)) return "—";
  if (seconds < 60) return `${commaRu(seconds, seconds < 10 ? 1 : 0)}\u00a0с`;
  if (seconds < 3600) return `${commaRu(seconds / 60, seconds < 600 ? 1 : 0)}\u00a0мин`;
  const hours = seconds / 3600;
  if (hours < 48) return `${commaRu(hours, hours < 10 ? 1 : 0)}\u00a0ч`;
  const days = Math.round(hours / 24);
  return `${days}\u00a0${pluralRu(days, "день", "дня", "дней")}`;
}
export function chatsPerDayRu(sessions: number, days: number): string {
  if (!(days > 0)) return "0";
  const perDay = sessions / days;
  return perDay >= 10 ? statNumberRu(Math.round(perDay)) : commaRu(perDay, 1);
}
const MONTHS_RU = ["янв", "фев", "мар", "апр", "мая", "июн", "июл", "авг", "сен", "окт", "ноя", "дек"];
export function dayLabelRu(day: string): string {
  const [, month, date] = day.split("-").map(Number);
  return `${date} ${MONTHS_RU[month - 1] ?? ""}`.trim();
}
/** Which days of the chart get a label: as many as fit, counted back from the last day. */
export function dayTicks(count: number, fit: number): number[] {
  const step = Math.max(1, Math.ceil(count / Math.max(1, fit)));
  return Array.from({ length: count }, (_, index) => index).filter((index) => (count - 1 - index) % step === 0);
}
const MODEL_BRANDS: Record<string, string> = { gpt: "GPT", glm: "GLM", minimax: "MiniMax", deepseek: "DeepSeek", grok: "Grok", claude: "Claude", mimo: "MiMo", gemini: "Gemini", qwen: "Qwen", kimi: "Kimi" };
const capital = (word: string) => word.charAt(0).toUpperCase() + word.slice(1);
/** One human name per model, as the settings page writes it: «GPT Terra», «GLM 5.4», «MiniMax M4». */
export function humanModelName(raw: string): string {
  const base = (raw.split("/").pop() || raw).toLowerCase().replace(/^(free|opencode)-/, "").replace(/-(free|worker|native-api)$/, "");
  const words = base.split("-").filter(Boolean);
  if (["haiku", "sonnet", "opus"].includes(base)) return `Claude ${capital(base)}`;
  if (words[0] === "gpt" && words.length > 2) return ["GPT", ...words.slice(2).map(capital)].join(" ");
  if (words[0] === "deepseek") return ["DeepSeek", ...words.slice(1).filter((word) => !/^v\d/.test(word)).map(capital)].join(" ");
  return words.map((word) => MODEL_BRANDS[word] ?? (/^[a-z]\d/.test(word) ? word.toUpperCase() : capital(word))).join(" ") || raw;
}
export function modelTotals(models: Array<{ name: string; count: number }>): Array<{ name: string; count: number }> {
  const totals = models.reduce((sum, item) => sum.set(humanModelName(item.name), (sum.get(humanModelName(item.name)) || 0) + item.count), new Map<string, number>());
  return [...totals].map(([name, count]) => ({ name, count })).sort((a, b) => b.count - a.count);
}
const coverageFor = (distribution: DistributionSummary, seconds: number) => distribution.coverage.find((item) => item.seconds === seconds)?.percent || 0;

function DailyChart({ days }: { days: Array<{ day: string; count: number }> }) {
  const ref = React.useRef<HTMLDivElement>(null);
  const [width, setWidth] = React.useState(0);
  React.useEffect(() => {
    const element = ref.current;
    if (!element || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(([entry]) => setWidth(entry.contentRect.width));
    observer.observe(element);
    return () => observer.disconnect();
  }, []);
  const count = days.length;
  const max = Math.max(1, ...days.map((item) => item.count));
  const ticks = dayTicks(count, width ? Math.floor(width / 88) : 4);
  return <div className="daily-chart" ref={ref}>
    <div className="daily-bars" role="img" aria-label="Количество чатов по дням" style={{ gridTemplateColumns: `repeat(${count}, minmax(0, 1fr))`, columnGap: count > 45 ? 1 : count > 14 ? 3 : 8 }}>
      {days.map((item) => <span key={item.day} title={`${dayLabelRu(item.day)}: ${statNumberRu(item.count)}`} style={{ height: `${Math.max(2, item.count / max * 100)}%` }} />)}
    </div>
    <div className="daily-axis" aria-hidden="true">{ticks.map((index) => {
      const at = (index + 0.5) / count * 100;
      return <b key={index} style={at > 92 ? { right: 0 } : at < 8 ? { left: 0 } : { left: `${at}%`, transform: "translateX(-50%)" }}>{dayLabelRu(days[index].day)}</b>;
    })}</div>
  </div>;
}

export function StatisticsView({ statistics, loading, error, days, onDays, onRefresh }: {
  statistics?: AgentActivityStatistics; loading: boolean; error?: string; days: number; onDays: (days: number) => void; onRefresh: () => void;
}) {
  const [harness, setHarness] = React.useState("all");
  const harnessName = (name: string) => (({ codex: "Codex", opencode: "OpenCode", zcode: "ZCode" } as Record<string, string>)[name] || name);
  const ranges = <div className="tabs" role="group" aria-label="Период статистики">{[7, 30, 90].map((value) => <button aria-pressed={days === value} key={value} onClick={() => onDays(value)}>{value} дней</button>)}</div>;
  if (!statistics || (statistics.refreshing && statistics.sample.sessionFiles === 0)) return <div className="statistics-loading">
    <div className="statistics-bar">{ranges}</div>{loading && <div className="session-loading-orbit"><span /><span /><span /></div>}
    <strong>{loading ? "Собираю статистику…" : "Статистика пока недоступна"}</strong>
    <small>{error || statistics?.refreshError || "Первый расчёт ещё не завершён."}</small>
    {statistics?.progress && <small role="status">{harnessName(statistics.progress.harness)}: {statistics.progress.total > 1 ? `${statNumberRu(statistics.progress.processed)} из ${statNumberRu(statistics.progress.total)} чатов` : "читаю источник…"}</small>}
    {!loading && <button className="btn" onClick={onRefresh}>Обновить</button>}
  </div>;
  const sources = statistics.byHarness || [];
  const selected = harness === "all" ? undefined : sources.find((item) => item.harness === harness);
  const data = selected || statistics;
  const thresholds = [30, 60, 120, 180, 300];
  const maxHistogram = Math.max(1, ...data.sameFileRevisits.histogram.map((item) => item.percent));
  const p = data.sameFileRevisits.percentilesSec;
  const ap = data.activityGaps.percentilesSec;
  const deep = data.deep;
  const byDay = deep.sessionsByDay || [];
  const busiest = byDay.reduce<{ day: string; count: number } | undefined>((top, item) => !top || item.count > top.count ? item : top, undefined);
  const models = modelTotals(deep.models);
  const shown = models.slice(0, 8);
  const rest = models.slice(8);
  const topModelMax = Math.max(1, ...shown.map((item) => item.count));
  const known = deep.durationSec.count > 0;
  const counted = new Date(statistics.generatedAt).toLocaleString("ru-RU", { day: "numeric", month: "long", hour: "2-digit", minute: "2-digit" });
  return <>
    <div className="statistics-bar">
      {ranges}
      <div className="tabs" role="group" aria-label="Среда статистики"><button aria-pressed={harness === "all"} onClick={() => setHarness("all")}>Все среды</button>{sources.map((item) => <button key={item.harness} aria-pressed={harness === item.harness} onClick={() => setHarness(item.harness)}>{harnessName(item.harness)}</button>)}</div>
      <button className="btn" disabled={loading} onClick={onRefresh}>{loading ? "Обновляю…" : "Обновить"}</button>
    </div>
    {(error || statistics.refreshError) && <div className="notice bad">Обновить не удалось: {error || statistics.refreshError}. Показан расчёт от {counted}.</div>}
    {loading && <div className="notice wait" role="status">Обновляю данные за {days} дней. Пока показан последний расчёт за {statistics.windowDays} дней.{statistics.progress && ` ${harnessName(statistics.progress.harness)}: ${statNumberRu(statistics.progress.processed)} из ${statNumberRu(statistics.progress.total)}.`}</div>}
    <div className="tiles statistics-tiles">
      <article className="tile"><span>Чаты</span><strong>{statNumberRu(deep.sessions)}</strong></article>
      <article className="tile"><span>Чатов в день</span><strong>{chatsPerDayRu(deep.sessions, statistics.windowDays)}</strong></article>
      <article className="tile"><span>Изменения файлов</span><strong>{statNumberRu(data.sample.pathWriteEvents)}</strong></article>
      <article className="tile"><span>Обычно работают</span><strong>{known ? statDurationRu(deep.durationSec.median) : "Нет данных"}</strong>{known && <small>самые долгие — {statDurationRu(deep.durationSec.p95)}</small>}</article>
    </div>
    {byDay.length > 0 && <section className="card statistics-chart-card">
      <h2 className="section-title">Чаты по дням{busiest && <small>больше всего — {statNumberRu(busiest.count)}, {dayLabelRu(busiest.day)}</small>}</h2>
      <DailyChart days={byDay} />
    </section>}
    {shown.length > 0 && <section className="card statistics-models">
      <h2 className="section-title">Модели</h2>
      <div className="ranked-bars model-bars">{shown.map((item) => <div className="ranked-row" key={item.name}><b title={item.name}>{item.name}</b><div><span style={{ width: `${item.count / topModelMax * 100}%` }} /></div><em>{statNumberRu(item.count)}</em></div>)}</div>
      {rest.length > 0 && <p className="hint">И ещё {rest.length} {pluralRu(rest.length, "модель", "модели", "моделей")}: {statNumberRu(rest.reduce((sum, item) => sum + item.count, 0))} {pluralRu(rest.reduce((sum, item) => sum + item.count, 0), "чат", "чата", "чатов")}.</p>}
    </section>}
    <details className="card statistics-details"><summary>Подробности</summary>
      <p>Длительность известна для {statPercentRu(deep.durationCoveragePercent)} чатов. {statistics.source.caveatRu}</p>
      <p>Источник не сообщает, завершился ли чат успешно, и не содержит названий проектов. Поэтому эти показатели не выводятся.</p>
      {sources.filter((item) => item.source.state !== "ready").map((item) => <p key={item.harness}>{harnessName(item.harness)}: {item.source.state === "partial" ? "данные доступны частично" : "источник недоступен"}{item.source.reason ? `. ${item.source.reason}` : ""}</p>)}
      <div className="coverage-legend"><span><i className="activity" />Следующая активность агента</span><span><i className="revisit" />Возврат к тому же файлу</span></div>
      <div className="coverage-chart">{thresholds.map((seconds) => { const activity = coverageFor(data.activityGaps, seconds); const revisit = coverageFor(data.sameFileRevisits, seconds); return <div className="coverage-row" key={seconds}><b>{statDurationRu(seconds)}</b><div className="coverage-bars"><div className="coverage-bar activity" style={{ width: `${activity}%` }}><span>{statPercentRu(activity)}</span></div><div className="coverage-bar revisit" style={{ width: `${revisit}%` }}><span>{statPercentRu(revisit)}</span></div></div></div>; })}</div>
      <h3>Возвраты к тому же файлу</h3>
      <div className="histogram">{data.sameFileRevisits.histogram.map((item) => <div className="histogram-column" key={item.label} title={`${item.label}: ${statPercentRu(item.percent)}`}><div className="histogram-value">{statPercentRu(item.percent)}</div><div className="histogram-track"><span style={{ height: `${Math.max(3, item.percent / maxHistogram * 100)}%` }} /></div><b>{item.label}</b></div>)}</div>
      <p>Обычно агент возвращается к тому же файлу через {statDurationRu(p.p50)}; долгие перерывы — {statDurationRu(p.p95)}.</p>
      <div className="percentile-table">{(["p50","p75","p90","p95","p99"] as const).map((key) => <div className="percentile-row" key={key}><b>{key.toUpperCase()}</b><span>Активность: {statDurationRu(ap[key])}</span><span>Файл: {statDurationRu(p[key])}</span></div>)}</div>
      <p>{statNumberRu(data.sample.toolCalls)} действий инструментов. Посчитано {counted}.</p>
    </details>
  </>;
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
  const issues = summarizeCostIssues(report?.issues || []);
  return <section className="card cost-section">
    <h2 className="section-title">Расходы на дела</h2>
    {[1, 7].map(n => <button key={n} style={target} aria-pressed={days === n} onClick={() => setDays(n)}>{n === 1 ? "Сегодня" : "7 дней"}</button>)}
    <button className="btn" style={target} onClick={reload}>Обновить</button>
    <div role="status">{report === undefined ? "Считаем…" : !report ? "Расходы недоступны" : report.jobs.length ? "По тарифам API · UTC" : "Нет данных за период"}</div>
    {issues.repeated > 0 || issues.other.length > 0 ? <details className="qp-details"><summary>Подробности</summary>{issues.repeated > 0 && <p>По {issues.repeated} чатам расход неизвестен.</p>}{issues.other.map(issue => <p key={issue}>{issue}</p>)}</details> : null}
    {report?.jobs.map(job => <details key={job.root}>
      <summary style={target}>${job.apiUsd.toFixed(4)} · {job.line}</summary>
      {job.branches.map(b => <div key={b.session} style={{ padding: "6px 12px" }}>
        <strong>{b.parent ? `${b.parent} → ` : ""}{b.session}</strong>
        {Object.entries(b.models).map(([model, a]) => <div key={model}>{model} · {a.unpriced ? "нет цены" : `$${a.apiUsd.toFixed(4)}`} · вызовов: {a.calls - a.subagentCalls}, у подагентов: {a.subagentCalls}</div>)}
      </div>)}
    </details>)}
  </section>;
}
import "./quota-page.css";
