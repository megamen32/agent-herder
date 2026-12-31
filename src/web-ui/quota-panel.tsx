import { SessionLink, type SessionLinkData } from "./session-link.js";
// Страница «Лимиты»: все подписки с отметкой прошедшего времени, расход по моделям и ключам.
// Линза расхода включается на сервере; когда она выключена, её ручки отдают enabled:false.
import React from "react";
import { createPortal } from "react-dom";
import "./model-results.css";
import { AccountOwner, accountMail, useAccountNames, type AccountName } from "./codex-quota-settings.js";
import { SwitchButton, SwitchedOffLine, useSwitchedOff, type SwitchedOffTitle } from "./switched-off.js";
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
export function summarizeCostIssues(issues: string[]): { repeated: number; other: string[] } {
  const repeated = issues.filter(issue => issue.startsWith("Codex rollout missing")).length;
  return { repeated, other: issues.filter(issue => !issue.startsWith("Codex rollout missing")) };
}
const LOAD_ERROR_TEXT = "Не удалось загрузить данные квоты.";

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

/** One bar's facts, decided in crates/herder/src/domain/limit_period.rs (mark). `endAt`: the reset the mark counts to when a held free reset comes before the provider's one; `note`: why one is left to burn. */
export type LimitMark = { usedPercent: number; passedPercent?: number | null; tone?: "neutral" | "amber" | "red"; caption?: string | null; aria?: string | null; endAt?: number | null; note?: string | null };
export type LimitWindow = LimitMark & { name: string; resetAt?: number | null };
export type Subscription = { id: string; title: string; account?: string | null; accountId?: string; reason?: string; plan?: string | null; known: boolean; windows: LimitWindow[]; left?: Array<{ model: string; tokens: number; items?: number }> };
type Band = { low: number; high: number };
type ModelRate = {
  model: string; level: "good" | "rough" | "none"; estimated: boolean; accuracy: string; steps: number;
  tokensPerPercent?: number | null; dollarsPerPercent?: number | null; dollarsPerPercentInterval?: Band | null;
  ratioTo?: string | null; ratio?: number | null; ratioInterval?: Band | null;
};
/** One subscription of crates/herder/src/application/limit_rates.rs. `timeline`: pieces of [time, percent], cut at each reset. */
export type AccountRates = { account: string; accountId?: string; title: string; steps: number; days: number; outsideUse: number; models: ModelRate[]; timeline?: Array<Array<[number, number]>> };
/** The answer of /api/settings/worker-models/subscriptions (application/coordination/limit_board.rs); `off`: the accounts switched off on the site. */
export type LimitBoard = { headline: string; subscriptions: Subscription[]; off?: SwitchedOffTitle[]; modelRates?: AccountRates[]; checkedAt?: string | null };

const WEEKDAY_IN = ["в воскресенье", "в понедельник", "во вторник", "в среду", "в четверг", "в пятницу", "в субботу"];
/** «Обновится в среду, 00:00»; today and tomorrow by name, farther by date. */
export function resetText(resetAt: number, now: Date): string {
  const at = new Date(resetAt * 1000);
  const time = at.toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit" });
  const day = (d: Date) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  const days = Math.round((day(at) - day(now)) / 86_400_000);
  if (days <= 0) return `Обновится сегодня в ${time}`;
  if (days === 1) return `Обновится завтра в ${time}`;
  if (days < 7) return `Обновится ${WEEKDAY_IN[at.getDay()]}, ${time}`;
  return `Обновится ${at.toLocaleDateString("ru-RU", { day: "numeric", month: "long" })}, ${time}`;
}
export const subscriptionName = (s: Pick<Subscription, "title" | "account">): string => s.account ? `${s.title} · ${s.account}` : s.title;
const share = (value: number) => Math.min(100, Math.max(0, value));

const numberRu = (value: number, digits = 1) => value.toLocaleString("ru-RU", { maximumFractionDigits: digits });
const tokensShort = (value: number) => value >= 1e9 ? `${numberRu(value / 1e9)} млрд` : `${numberRu(value / 1e6, value < 1e7 ? 1 : 0)} млн`;
const leftRows = (s: Subscription) => s.known && Array.isArray(s.left) ? s.left.filter(row => row && typeof row.model === "string" && !!row.model.trim() && Number.isFinite(row.tokens) && row.tokens >= 0) : [];
export const leftScale = (subs: readonly Subscription[]) => subs.flatMap(leftRows).reduce((max, row) => Math.max(max, row.tokens), 0) || 1;
const leftCount = (tokens: number, compact = true) => tokens > 0 && tokens < 1 ? "< 1 токена" : `${compact && tokens >= 1e6 ? tokensShort(tokens) : numberRu(tokens, 0)} токенов`;
const leftDetails = "Оценка по прошлому расходу недельного лимита; не учитывает окно 5 ч.";
const itemsPlural = new Intl.PluralRules("ru-RU");
const itemWords: Record<string, string> = { one: "дело", few: "дела" };
const itemsCount = (items: number) => `≈ ${numberRu(items, 0)} ${itemWords[itemsPlural.select(items)] ?? "дел"}`;
export function LimitTokensLeft({ sub, scale }: { sub: Subscription; scale: number }) {
  const rows = leftRows(sub);
  if (!rows.length) return sub.known ? <div className="limit-left-unknown" title={leftDetails}>Нет оценки остатка токенов</div> : null;
  return <div className="limit-left" title={leftDetails}>
    <small>Примерно осталось до сброса недели</small>
    {rows.map(({ model, tokens, items }) => <div key={model} className="limit-left-row">
      <div className="limit-left-label"><span>{humanModelName(model)}</span><b>≈ {leftCount(tokens)}{items != null && Number.isSafeInteger(items) && items >= 0 ? ` · ${itemsCount(items)}` : ""}</b></div>
      <div className="limit-left-track" role="img" aria-label={`${humanModelName(model)}: примерно ${leftCount(tokens, false)}; ${leftDetails}`}><div className="limit-left-fill" style={{ width: `${share(tokens / scale * 100)}%` }} /></div>
    </div>)}
  </div>;
}
const span = (band: Band | null | undefined, unit = "") => band ? ` (от ${unit}${numberRu(band.low)} до ${unit}${numberRu(band.high)})` : "";
const DAY = 86_400_000;

/** The last 14 days of the used percent beside an even use of the week. */
export function RateTimeline({ pieces, title }: { pieces: Array<Array<[number, number]>>; title: string }) {
  const all = pieces.flat();
  if (all.length < 3) return null;
  const last = Math.max(...all.map(([at]) => at));
  const from = last - 14 * DAY;
  const x = (at: number) => ((at - from) / (14 * DAY) * 100).toFixed(2);
  const y = (percent: number) => (30 - Math.min(100, percent) * 0.28).toFixed(2);
  return <figure className="qp-rate-timeline">
    <figcaption>Использовано недели за последние 14 дней. Тонкая линия: ровный расход.</figcaption>
    <svg viewBox="0 0 100 32" preserveAspectRatio="none" role="img" aria-label={`${title}: сейчас использовано ${numberRu(all[all.length - 1][1], 0)} % недели`}>
      {pieces.map((piece, index) => {
        // Even use passes through nothing at the start of the week; its start is the first point of the piece.
        const end = Math.min(last, piece[0][0] + 7 * DAY);
        const even = piece[0][1] + (end - piece[0][0]) / (7 * DAY) * 100;
        return <React.Fragment key={index}>
          <line x1={x(piece[0][0])} y1={y(piece[0][1])} x2={x(end)} y2={y(even)} />
          <polyline points={piece.map(([at, percent]) => `${x(at)},${y(percent)}`).join(" ")} />
        </React.Fragment>;
      })}
    </svg>
  </figure>;
}

function RateDetails({ account }: { account: AccountRates }) {
  const known = account.models.filter(rate => rate.level !== "none" && rate.tokensPerPercent);
  const unknown = account.models.filter(rate => !known.includes(rate));
  return <details className="qp-rate-details"><summary>Подробности</summary>
    {known.map(rate => <div className="qp-model-limit-row" key={rate.model}>
      <div className="row-top"><span>{humanModelName(rate.model)}</span><span className="qp-muted">{rate.accuracy}</span></div>
      <p>1 % недели = {tokensShort(rate.tokensPerPercent ?? 0)} токенов{rate.ratio && rate.ratioTo ? <>. За те же токены берёт в {numberRu(rate.ratio)} раза больше, чем {humanModelName(rate.ratioTo)}</> : null}</p>
      <p>1 % недели = ${numberRu(rate.dollarsPerPercent ?? 0)} по ценам API{span(rate.dollarsPerPercentInterval, "$")}{rate.ratio ? `, отношение ${numberRu(rate.ratio)}${span(rate.ratioInterval)}` : ""}.</p>
    </div>)}
    {unknown.length > 0 && <p className="qp-muted">{known.length ? "Мало данных: " : "Данных пока мало: "}{unknown.map(rate => humanModelName(rate.model)).join(", ")}.</p>}
    {account.outsideUse >= 0.05 && <p className="qp-muted">Часть лимита тратится мимо пастуха (около {Math.round(account.outsideUse * 100)} %), поэтому цифры примерные.</p>}
    <p>Посчитано по {account.steps} изменениям процента за {account.days} дней. У каждого запроса записана его модель, поэтому параллельные чаты счёту не мешают.{known.some(rate => rate.estimated) ? " «По цене» значит, что сама модель не измерена и взята общая цифра аккаунта." : ""}</p>
    <RateTimeline pieces={account.timeline ?? []} title={account.title} />
  </details>;
}
export function ModelLimitSection({ accounts, subscriptions = [] }: { accounts?: AccountRates[]; subscriptions?: Subscription[] }) {
  const shown = accounts?.filter(account => account.models?.length) ?? [], subs = subscriptions.filter(sub => sub.known), scale = leftScale(subs);
  const attached = (a: AccountRates) => !!a.accountId && shown.filter(r => r.accountId === a.accountId).length === 1 && subscriptions.filter(s => s.accountId === a.accountId).length === 1 && subs.some(s => s.accountId === a.accountId);
  if (!shown.length && !subs.length) return null;
  return <div className="qp-model-limits">
    <h2 className="section-title">Остаток токенов по моделям</h2>
    {subs.map(sub => {
      const details = shown.find(a => a.accountId === sub.accountId && attached(a));
      return <div className="qp-model-limit-account" key={sub.id}><strong>{subscriptionName(sub)}</strong><LimitTokensLeft sub={sub} scale={scale} />{details && <RateDetails account={details} />}</div>;
    })}
    {shown.filter(a => !attached(a)).map(a => <div className="qp-model-limit-account" key={a.account}><strong>{a.title}</strong><RateDetails account={a} /></div>)}
  </div>;
}

/** A limit bar: the filled part is what was used, the thin line is how much of the period has passed. */
export function LimitBar({ window: w, now = new Date() }: { window: LimitWindow; now?: Date }) {
  const used = Math.round(w.usedPercent);
  const passed = w.passedPercent == null ? undefined : share(w.passedPercent);
  return <div className={`limit-bar tone-${w.tone ?? "neutral"}`}>
    <div className="limit-bar-head"><span>{w.name}</span><b>использовано {used} %</b></div>
    <div className="limit-bar-track">
      <div className="limit-bar-fill" style={{ width: `${share(w.usedPercent)}%` }} />
      {passed != null && <span className="limit-bar-mark" role="img" aria-label={w.aria || w.caption || `Прошло ${Math.round(passed)} % периода`} style={{ left: `${passed}%` }} />}
    </div>
    {passed != null && w.caption && <small className="limit-bar-caption" aria-hidden="true" style={{ marginLeft: `${passed}%`, transform: `translateX(-${passed}%)` }}>{w.caption}</small>}
    {w.note ? <small className="limit-bar-reset">{w.note}</small> : null}
    {(w.endAt ?? w.resetAt) ? <small className="limit-bar-reset">{resetText(w.endAt ?? w.resetAt ?? 0, now)}</small> : null}
  </div>;
}

/** The fullest window of the subscription a chat's model belongs to; of all subscriptions when none fits. */
export function ringLimit(subs: readonly Subscription[], model?: string): { sub: Subscription; window: LimitWindow } | undefined {
  const brand = model ? humanModelName(model).split(" ")[0].replace("GPT", "ChatGPT") : undefined;
  const all = subs.flatMap(sub => sub.windows.map(window => ({ sub, window })));
  const own = all.filter(({ sub }) => sub.title === brand);
  return (own.length ? own : all).reduce<{ sub: Subscription; window: LimitWindow } | undefined>((top, next) => !top || next.window.usedPercent > top.window.usedPercent ? next : top, undefined);
}

export function peekReset(resetAt: number, now: Date): string {
  const at = new Date(resetAt * 1000);
  const time = at.toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit" });
  const midnight = (d: Date) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  const days = Math.round((midnight(at) - midnight(now)) / DAY);
  if (days <= 0) return `сброс в ${time}`;
  if (days === 1) return `сброс завтра в ${time}`;
  if (days < 7) return `сброс в ${at.toLocaleDateString("ru-RU", { weekday: "short" })}, ${time}`;
  return `сброс ${at.toLocaleDateString("ru-RU", { day: "numeric", month: "short" })}, ${time}`;
}

type Box = { left: number; top: number; right: number; bottom: number };
type Size = { width: number; height: number };
/** Where the panel goes: beside or above its button, always inside the screen. */
export function peekPlace(anchor: Box, size: Size, view: Size, side: "right" | "top"): { left: number; top: number } {
  const inside = (at: number, length: number, room: number) => Math.max(12, Math.min(at, room - length - 12));
  if (side === "right") return { left: inside(anchor.right + 8, size.width, view.width), top: inside(anchor.top, size.height, view.height) };
  const above = anchor.top - size.height - 8;
  return { left: inside(anchor.left, size.width, view.width), top: above >= 12 ? above : inside(anchor.bottom + 8, size.height, view.height) };
}

export function LimitPeekBody({ board, accounts = [], now = new Date() }: { board?: LimitBoard | null; accounts?: readonly AccountName[]; now?: Date }) {
  if (board === undefined) return <p role="status">Читаю лимиты…</p>;
  if (!board) return <p>Лимиты сейчас не прочитать.</p>;
  const scale = leftScale(board.subscriptions);
  return <>{board.subscriptions.map(sub => <div className="limit-peek-sub" key={sub.id}>
    <div className="limit-peek-name"><strong>{subscriptionName(sub)}</strong><small>{accountMail(accounts, sub.accountId)}</small></div>
    {sub.windows.length ? sub.windows.map(w => <div className={`limit-peek-row tone-${w.tone ?? "neutral"}`} key={w.name}>
      <span>{w.name}</span>
      <div className="limit-bar-track"><div className="limit-bar-fill" style={{ width: `${share(w.usedPercent)}%` }} />{w.passedPercent != null && <span className="limit-bar-mark" style={{ left: `${share(w.passedPercent)}%` }} />}</div>
      <b>{Math.round(w.usedPercent)} %</b>
      <small>{(w.endAt ?? w.resetAt) ? peekReset(w.endAt ?? w.resetAt ?? 0, now) : ""}</small>
    </div>) : <small>{sub.reason ?? "Остаток неизвестен"}</small>}
    <LimitTokensLeft sub={sub} scale={scale} />
  </div>)}
  <small className="limit-peek-legend">Черта на полоске: сколько времени уже прошло.</small></>;
}

const boardStore: { board?: LimitBoard | null; at: number; reading: boolean; tell: Set<() => void> } = { at: 0, reading: false, tell: new Set() };
/** One reading for every ring on the page; the server itself reads the plans at most every 3 minutes. */
function readBoard(again = false) {
  if (boardStore.reading || (!again && Date.now() - boardStore.at < 60_000)) return;
  boardStore.reading = true;
  void getJson<LimitBoard>("/api/settings/worker-models/subscriptions")
    .then(data => Array.isArray(data?.subscriptions) ? data : undefined, () => undefined)
    .then(board => {
      boardStore.board = board ?? boardStore.board ?? null;
      boardStore.at = Date.now(); boardStore.reading = false;
      boardStore.tell.forEach(tell => tell());
    });
}
function useLimitBoard() {
  const off = useSwitchedOff();
  React.useEffect(() => {
    // A switch on the site reads the board again, so a switched-off account leaves the rings at once.
    readBoard(true);
    const timer = setInterval(() => { if (!document.hidden) readBoard(); }, 180_000);
    return () => clearInterval(timer);
  }, [off]);
  return React.useSyncExternalStore(tell => { boardStore.tell.add(tell); return () => boardStore.tell.delete(tell); }, () => boardStore.board, () => undefined);
}

/** Every limit at once while the pointer or the keyboard is on `children`; no click needed. A tap opens and closes it. */
export function LimitPeek({ side, tap = false, children }: { side: "right" | "top"; tap?: boolean; children: React.ReactNode }) {
  const board = useLimitBoard(), accounts = useAccountNames();
  const anchor = React.useRef<HTMLSpanElement>(null), panel = React.useRef<HTMLDivElement>(null), closing = React.useRef(0);
  const [open, setOpen] = React.useState(false);
  const [place, setPlace] = React.useState<{ left: number; top: number }>();
  const show = () => { clearTimeout(closing.current); readBoard(); setOpen(true); };
  // Time enough to move the pointer over the gap into the panel.
  const hide = () => { clearTimeout(closing.current); closing.current = window.setTimeout(() => setOpen(false), 150); };
  React.useEffect(() => () => clearTimeout(closing.current), []);
  React.useLayoutEffect(() => {
    // The wrapper has no box of its own: the button inside it is the anchor.
    const button = anchor.current?.firstElementChild;
    if (!open || !button || !panel.current) return setPlace(undefined);
    const { width, height } = panel.current.getBoundingClientRect();
    setPlace(peekPlace(button.getBoundingClientRect(), { width, height }, { width: window.innerWidth, height: window.innerHeight }, side));
  }, [open, board, side]);
  React.useEffect(() => {
    if (!open) return;
    const outside = (event: PointerEvent) => { if (![anchor.current, panel.current].some(box => box?.contains(event.target as Node))) setOpen(false); };
    const escape = (event: KeyboardEvent) => { if (event.key === "Escape") setOpen(false); };
    document.addEventListener("pointerdown", outside); document.addEventListener("keydown", escape);
    return () => { document.removeEventListener("pointerdown", outside); document.removeEventListener("keydown", escape); };
  }, [open]);
  return <span className="limit-peek-anchor" ref={anchor}
    onPointerEnter={event => { if (event.pointerType === "mouse") show(); }} onPointerLeave={event => { if (event.pointerType === "mouse") hide(); }}
    onFocus={event => { if (event.target.matches(":focus-visible")) show(); }} onBlur={hide}
    onClick={event => { if (tap && !panel.current?.contains(event.target as Node)) { if (open && (event.nativeEvent as PointerEvent).pointerType !== "mouse") setOpen(false); else show(); } }}>
    {children}
    {open && createPortal(<div ref={panel} className="limit-peek" role="group" aria-label="Лимиты подписок" style={place ?? { left: 0, top: 0, visibility: "hidden" }}><LimitPeekBody board={board} accounts={accounts} /></div>, document.body)}
  </span>;
}

/** The small ring beside the model of a chat, like the one of Claude Code. */
export function LimitRing({ model }: { model?: string }) {
  const board = useLimitBoard();
  const top = board ? ringLimit(board.subscriptions, model) : undefined;
  const used = top ? share(top.window.usedPercent) : 0;
  return <LimitPeek side="top" tap><button type="button" className={`limit-ring tone-${top?.window.tone ?? "neutral"}`} aria-label={top ? `Лимиты. ${subscriptionName(top.sub)}, ${top.window.name.toLowerCase()}: использовано ${Math.round(used)} %` : "Лимиты"}>
    <svg viewBox="0 0 24 24" aria-hidden="true" fill="none" strokeWidth="3"><circle className="limit-ring-track" cx="12" cy="12" r="8" /><circle className="limit-ring-used" cx="12" cy="12" r="8" pathLength={100} strokeDasharray={`${used} 100`} transform="rotate(-90 12 12)" /></svg>
  </button></LimitPeek>;
}

export function SubscriptionLimits({ request }: { request: <T>(path: string) => Promise<T> }) {
  const [board, setBoard] = React.useState<LimitBoard | null>();
  const [saved, setSaved] = React.useState(0);
  const accounts = useAccountNames(), off = useSwitchedOff();
  React.useEffect(() => {
    let active = true;
    const load = () => request<LimitBoard>("/api/settings/worker-models/subscriptions")
      .then(data => { if (active) setBoard(Array.isArray(data?.subscriptions) ? data : null); })
      .catch(() => { if (active) setBoard(previous => previous ?? null); });
    void load();
    // The server reads the plans at most every 3 minutes.
    const timer = setInterval(() => { void load(); }, 180_000);
    return () => { active = false; clearInterval(timer); };
  }, [request, saved, off]);
  return <section className="card limit-board">
    <h2 className="section-title">Подписки</h2>
    <SwitchedOffLine titles={board?.off} />
    {board === undefined ? <p role="status">Читаю лимиты подписок…</p>
      : !board ? <p className="empty">Лимиты подписок сейчас не прочитать. Страница попробует снова через 3 минуты.</p>
      : <>
        <p className="limit-headline">{board.headline}</p>
        {board.subscriptions.map(s => <div className="limit-sub" key={s.id}>
          <div className="row-top"><strong>{subscriptionName(s)}</strong>{s.plan && <span className="qp-muted">Тариф: {s.plan}</span>}{s.accountId && <SwitchButton kind="account" id={s.accountId} />}</div>
          <AccountOwner account={accounts.find(account => account.id === s.accountId)} onSaved={() => setSaved(count => count + 1)} />
          {s.known && s.windows.length ? s.windows.map(w => <LimitBar key={w.name} window={w} />) : <span className="qp-muted">{s.reason ?? "Остаток неизвестен"}</span>}
        </div>)}
        <ModelLimitSection accounts={board.modelRates} subscriptions={board.subscriptions} />
      </>}
  </section>;
}

export function QuotaPanel() {
  const [summary, setSummary] = React.useState<Summary[]>([]);
  const [keys, setKeys] = React.useState<KeySummary[]>([]);
  const [rows, setRows] = React.useState<Row[]>([]);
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
      const [summaryData, keyData, rowData] = await Promise.all([
        getJson<Summary[]>(`/api/quota-lens/summary?${params}`),
        getJson<KeySummary[]>(`/api/quota-lens/keys?days=${days}`),
        getJson<Row[]>(`/api/quota-lens/rows?${params}`),
      ]);
      if (!Array.isArray(summaryData)) { setError(String((summaryData as any)?.error ?? "")); return; }
      setError("");
      setSummary(summaryData);
      setKeys(Array.isArray(keyData) ? keyData : []);
      setRows(Array.isArray(rowData) ? rowData : []);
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
/**
 * The one human name of a model, everywhere on the site, always with the recorded version: «GPT-6.2 Sol», «GLM 5.4»,
 * «MiniMax M4». A record without a version gets none. The way it runs (provider, effort, fast, free) is no part of the name.
 */
export function humanModelName(raw: string): string {
  const base = (raw.trim().split("/").pop() || raw).toLowerCase().replace(/\$\w+$|\[\w+\]$/, "").replace(/--fast$/, "")
    .replace(/^(free|opencode)-/, "").replace(/-(free|worker|native-api)$/, "").replace(/-20\d{6}$/, "")
    .replace(/^(gpt-.+)-(minimal|low|medium|high|xhigh|max)$/, "$1");
  if (["haiku", "sonnet", "opus", "fable"].includes(base)) return `Claude ${capital(base)}`;
  const words = base.replace(/(?<=-\d+)-(?=\d+(-|$))/g, ".").split(/[-_\s]+/).filter(Boolean)
    .map((word) => MODEL_BRANDS[word] ?? (/^[a-z]\d/.test(word) ? word.toUpperCase() : capital(word)));
  if (words[0] === "GPT" && /^\d/.test(words[1] ?? "")) words.splice(0, 2, `GPT-${words[1]}`);
  return words.join(" ") || raw;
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
type Branch = { session: string; link?: SessionLinkData; parentLink?: SessionLinkData; models: Record<string, Amount> };
type Job = { root: string; rootLink?: SessionLinkData; line: string; apiUsd: number; branches: Branch[] };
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
  return <><CostSection days={days} setDays={setDays} reload={reload} report={report} /><ModelResults request={request} /></>;
}

export function CostSection({ days, setDays, reload, report }: {
  days: number; setDays: (days: number) => void; reload: () => void; report?: Report | null;
}) {
  const issues = summarizeCostIssues(report?.issues || []);
  return <section className="card cost-section">
    <h2 className="section-title">Расходы на дела</h2>
    <div className="cost-toolbar">
      <div className="tabs" role="group" aria-label="Период расходов">{[1, 7].map(n => <button key={n} className="pick" style={target} aria-pressed={days === n} onClick={() => setDays(n)}>{n === 1 ? "Сегодня" : "7 дней"}</button>)}</div>
      <button className="btn" style={target} onClick={reload}>Обновить</button>
    </div>
    <div role="status">{report === undefined ? "Считаем…" : !report ? "Расходы недоступны" : report.jobs.length ? "По тарифам API · UTC" : "Нет данных за период"}</div>
    {issues.repeated > 0 || issues.other.length > 0 ? <details className="qp-details"><summary>Подробности</summary>{issues.repeated > 0 && <p>По {issues.repeated} чатам расход неизвестен.</p>}{issues.other.map(issue => <p key={issue}>{issue}</p>)}</details> : null}
    {report?.jobs.map(job => <details key={job.root}>
      <summary style={target}>${job.apiUsd.toFixed(4)} · {job.line} <SessionLink link={job.rootLink}/></summary>
      {job.branches.map(b => <div key={b.session} style={{ padding: "6px 12px" }}>
        <strong>{b.parentLink && <><SessionLink link={b.parentLink}/> → </>}<SessionLink link={b.link}/></strong>
        {Object.entries(b.models).map(([model, a]) => <div key={model} title={model}>{humanModelName(model)} · {a.unpriced ? "нет цены" : `$${a.apiUsd.toFixed(4)}`} · вызовов: {a.calls - a.subagentCalls}, у подагентов: {a.subagentCalls}</div>)}
      </div>)}
    </details>)}
  </section>;
}
import "./quota-page.css";
export { ClaudeSigninPanel } from "./claude-signin-panel.js";

// «Что модели доводят до конца»: результаты дел, которые раздал пастух, по моделям и размерам.

export type ResultCell = {
  model: string; size: "S" | "M" | "L"; given: number; first: number; repaired: number; givenOn: number; notDone: number; cut: number;
  percent: { first: number; repaired: number; givenOn: number; notDone: number } | null;
  minutes: number | null; usd: number | null; sparse: boolean;
};
export type Results = { cells: ResultCell[]; issues: string[] };
type Reply = { isError?: boolean; structuredContent?: { results?: Results } | null; content?: Array<{ type?: string; text?: string }> };
export type ResultLine = { key: string; name: string; size: string; figures: Array<{ label: string; value: string }>; note?: string };

export const COLUMNS = ["Дали", "С первого ответа", "После правок", "Передали дальше", "Не сделали", "Прервано", "Обычно до ответа", "Обычно стоит"];
const SIZES = { S: 0, M: 1, L: 2 } as const;

export function minutesRu(minutes: number): string {
  if (minutes < 1) return "меньше минуты";
  const whole = Math.round(minutes);
  return whole < 60 ? `${whole} мин` : `${Math.floor(whole / 60)} ч${whole % 60 ? ` ${whole % 60} мин` : ""}`;
}

/** What the page writes in each cell: counts, shares from 20 tries on, time and price. */
export function resultLines(cells: ResultCell[]): ResultLine[] {
  const share = (count: number, percent?: number) => percent === undefined ? String(count) : `${count} · ${percent} %`;
  return cells.map(cell => ({ cell, name: humanModelName(cell.model) }))
    .sort((a, b) => a.name.localeCompare(b.name) || SIZES[a.cell.size] - SIZES[b.cell.size])
    .map(({ cell, name }) => ({
      key: `${cell.model} ${cell.size}`, name, size: cell.size,
      figures: [
        String(cell.given), share(cell.first, cell.percent?.first), share(cell.repaired, cell.percent?.repaired),
        share(cell.givenOn, cell.percent?.givenOn), share(cell.notDone, cell.percent?.notDone), String(cell.cut),
        cell.minutes === null ? "нет данных" : minutesRu(cell.minutes),
        cell.usd === null ? "нет цены" : `$${cell.usd.toFixed(2)}`,
      ].map((value, index) => ({ label: COLUMNS[index], value })),
      note: cell.sparse ? "мало данных" : undefined,
    }));
}

/** The table out of the answer of `goal_list`, structured or as text. */
export function resultsOf(reply: Reply | null | undefined): Results | null {
  if (!reply || reply.isError) return null;
  let results = reply.structuredContent?.results;
  if (!results) {
    try { results = JSON.parse(reply.content?.find(part => part.text)?.text || "null")?.results; } catch { results = undefined; }
  }
  return results && Array.isArray(results.cells) ? results : null;
}

export function ModelResultsCard({ results, reload }: { results?: Results | null; reload: () => void }) {
  const lines = results ? resultLines(results.cells) : [];
  return <section className="card model-results">
    <h2 className="section-title">Что модели доводят до конца</h2>
    <p className="hint">Только дела, которые раздал пастух. «Прервано» — перезапуск пастуха или кончился лимит, модели это не в минус. Время — от выдачи до ответа, цена — по тарифам API.</p>
    <button className="btn" onClick={reload}>Обновить</button>
    {results === undefined && <p role="status">Считаем…</p>}
    {results === null && <p className="notice bad">Результаты сейчас недоступны. Попробуйте «Обновить».</p>}
    {results && results.issues.map(issue => <p className="notice wait" key={issue}>{issue}</p>)}
    {results && !lines.length && <div className="empty"><strong>Пока нечего сравнить</strong>Здесь появятся дела, которые пастух раздал моделям.</div>}
    {lines.length > 0 && <div className="model-results-scroll"><table>
      <thead><tr><th scope="col">Модель</th><th scope="col">Размер</th>{COLUMNS.map(column => <th scope="col" key={column}>{column}</th>)}</tr></thead>
      <tbody>{lines.map(line => <tr key={line.key} className={line.note ? "sparse" : undefined}>
        <th scope="row">{line.name}{line.note && <small>{line.note}</small>}</th>
        <td data-label="Размер">{line.size}</td>
        {line.figures.map(figure => <td key={figure.label} data-label={figure.label}>{figure.value}</td>)}
      </tr>)}</tbody>
    </table></div>}
    {results && results.cells.length > 0 && <details className="qp-details"><summary>Подробности</summary>
      <p>Доли пишутся, когда у модели этого размера 20 дел и больше, прерванные не считаются. Меньше 5 дел — числа серые, «мало данных».</p>
      <p>Цена известна для дел последних 7 дней; дело, где хоть один чат без цены, в цену не входит.</p>
    </details>}
  </section>;
}

export function ModelResults({ request }: { request: <T>(path: string) => Promise<T> }) {
  const [refresh, reload] = React.useReducer((n: number) => n + 1, 0);
  const [results, setResults] = React.useState<Results | null>();
  React.useEffect(() => {
    let active = true;
    setResults(undefined);
    const query = new URLSearchParams({ tool: "goal_list", arguments: JSON.stringify({ results: true }) });
    request<Reply>(`/api/progress?${query}`).then(reply => { if (active) setResults(resultsOf(reply)); })
      .catch(() => { if (active) setResults(null); });
    return () => { active = false; };
  }, [refresh, request]);
  return <ModelResultsCard results={results} reload={reload} />;
}
