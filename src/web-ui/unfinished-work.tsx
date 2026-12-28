import React from "react";
import { relativeTimeRu } from "./session-list.js";
import { harnessLabel } from "./session-list-quick-filters.js";
import "./unfinished-work.css";

/**
 * «Начато, но не закончено»: незакрытые цели и дела всех харнессов одним списком.
 * Экран только читает. Возобновить сессию отсюда нельзя: старый контекст устарел,
 * и продолжение впустую тратит токены.
 */

export type UnfinishedState = "active" | "paused" | "blocked" | "limited" | "stopped" | "open_items";

export type UnfinishedItem = {
  harness: string;
  id: string;
  title: string;
  goal: string | null;
  state: UnfinishedState;
  cwd: string | null;
  project: string | null;
  movedAtMs: number;
  remaining: string[];
  openCount: number;
  doneCount: number;
};

export type UnfinishedAnswer = {
  items: UnfinishedItem[];
  degraded: Array<{ harness: string; error: string; lastReadAtMs: number | null }>;
  readAtMs: number;
};

export type UnfinishedFilter = { harness: string; project: string };

export const NO_PROJECT = "Без проекта";
const PAGE_SIZE = 50;

const STATE_LABELS: Record<UnfinishedState, string> = {
  active: "Цель открыта",
  paused: "На паузе",
  blocked: "Заблокирована",
  limited: "Кончился лимит",
  stopped: "Остановилась",
  open_items: "Есть открытые дела",
};

/** Новое состояние с сервера не ломает строку. */
export const stateLabel = (state: string): string => STATE_LABELS[state as UnfinishedState] ?? "Не закончена";

const projectOf = (item: UnfinishedItem): string => item.project ?? NO_PROJECT;

export function filterItems(items: readonly UnfinishedItem[], filter: UnfinishedFilter): UnfinishedItem[] {
  return items.filter((item) => (!filter.harness || item.harness === filter.harness) && (!filter.project || projectOf(item) === filter.project));
}

/** Значения с их числом, самые частые первыми. */
export function countBy(items: readonly UnfinishedItem[], key: "harness" | "project"): Array<{ value: string; count: number }> {
  const counts = new Map<string, number>();
  for (const item of items) {
    const value = key === "project" ? projectOf(item) : item.harness;
    counts.set(value, (counts.get(value) ?? 0) + 1);
  }
  return [...counts].map(([value, count]) => ({ value, count })).sort((a, b) => b.count - a.count || a.value.localeCompare(b.value));
}

/** «Осталось 7, сделано 3»; у цели без списка дел счёта нет. */
export function progressText(item: Pick<UnfinishedItem, "openCount" | "doneCount">): string {
  if (item.openCount + item.doneCount === 0) return "";
  return `Осталось ${item.openCount}, сделано ${item.doneCount}`;
}

export function degradedText(entry: UnfinishedAnswer["degraded"][number]): string {
  const name = harnessLabel(entry.harness);
  if (entry.lastReadAtMs === null) return `${name}: сейчас не прочитать, этих данных в списке нет.`;
  return `${name}: сейчас не прочитать, показано последнее прочитанное (${new Date(entry.lastReadAtMs).toLocaleString("ru-RU")}).`;
}

/** Ссылка на переписку в этом же интерфейсе. */
export const sessionHref = (item: Pick<UnfinishedItem, "harness" | "id">): string => `/#/session/${encodeURIComponent(`${item.harness}:${item.id}`)}`;

export async function readUnfinished(request: typeof fetch = fetch): Promise<UnfinishedAnswer> {
  const response = await request("/api/unfinished", { credentials: "same-origin", cache: "no-store", headers: { accept: "application/json" } });
  if (!response.ok) throw new Error(`unfinished_${response.status}`);
  return await response.json() as UnfinishedAnswer;
}

function Row({ item }: { item: UnfinishedItem }) {
  const progress = progressText(item);
  const moved = new Date(item.movedAtMs);
  const hidden = item.openCount - item.remaining.length;
  return <li className="unfinished-row">
    <div className="unfinished-row-head">
      {item.harness === "openchamber" ? <span>{item.title}</span> : <a href={sessionHref(item)}>{item.goal ?? item.title}</a>}
      <time dateTime={moved.toISOString()} title={moved.toLocaleString("ru-RU")}>{relativeTimeRu(moved.toISOString())}</time>
    </div>
    <p className="unfinished-row-meta">
      <span className={`unfinished-state unfinished-state-${item.state}`}>{stateLabel(item.state)}</span>
      <span>{harnessLabel(item.harness)}</span>
      <span title={item.cwd ?? undefined}>{projectOf(item)}</span>
      {progress && <span>{progress}</span>}
    </p>
    {item.remaining.length > 0 && <ul className="unfinished-items">
      {item.remaining.map((text, index) => <li key={index}>{text}</li>)}
      {hidden > 0 && <li className="unfinished-more">и ещё {hidden}</li>}
    </ul>}
  </li>;
}

export function UnfinishedList({ answer, filter, onFilter, limit, onMore }: {
  answer: UnfinishedAnswer; filter: UnfinishedFilter; onFilter: (filter: UnfinishedFilter) => void; limit: number; onMore: () => void;
}) {
  const shown = filterItems(answer.items, filter);
  const harnesses = countBy(answer.items, "harness");
  const projects = countBy(filterItems(answer.items, { ...filter, project: "" }), "project");
  return <>
    {answer.degraded.length > 0 && <div className="unfinished-degraded" role="status">{answer.degraded.map((entry) => <p key={entry.harness}>{degradedText(entry)}</p>)}</div>}
    <div className="unfinished-filters">
      <div className="unfinished-harnesses" role="group" aria-label="Харнесс">
        <button type="button" aria-pressed={!filter.harness} onClick={() => onFilter({ harness: "", project: "" })}>Все <small>{answer.items.length}</small></button>
        {harnesses.map(({ value, count }) => <button type="button" key={value} aria-pressed={filter.harness === value} onClick={() => onFilter({ harness: value, project: "" })}>{harnessLabel(value)} <small>{count}</small></button>)}
      </div>
      <label>Проект <select value={filter.project} onChange={(event) => onFilter({ ...filter, project: event.target.value })}>
        <option value="">Все проекты</option>
        {projects.map(({ value, count }) => <option key={value} value={value}>{value} ({count})</option>)}
      </select></label>
    </div>
    {shown.length === 0
      ? <p className="unfinished-empty">{answer.degraded.length > 0 ? "В прочитанных данных незаконченной работы не нашлось." : "Незаконченной работы не нашлось."}</p>
      : <ul className="unfinished-list">{shown.slice(0, limit).map((item) => <Row key={`${item.harness}:${item.id}`} item={item} />)}</ul>}
    {shown.length > limit && <button type="button" className="unfinished-next" onClick={onMore}>Показать ещё {Math.min(PAGE_SIZE, shown.length - limit)} из {shown.length - limit}</button>}
  </>;
}

/** Читается, только когда его развернули: сервер обходит хранилища всех харнессов. */
export function UnfinishedWork(): React.ReactElement {
  const [answer, setAnswer] = React.useState<UnfinishedAnswer>();
  const [failed, setFailed] = React.useState(false);
  const [open, setOpen] = React.useState(false);
  const [filter, setFilter] = React.useState<UnfinishedFilter>({ harness: "", project: "" });
  const [limit, setLimit] = React.useState(PAGE_SIZE);
  const load = React.useCallback(() => {
    setFailed(false);
    readUnfinished().then(setAnswer, () => setFailed(true));
  }, []);
  React.useEffect(() => { if (open) load(); }, [open, load]);
  return <details className="unfinished-work" onToggle={(event) => setOpen(event.currentTarget.open)}>
    <summary>Начатые и брошенные сессии</summary>
    <p className="unfinished-lead">Цели и дела, которые остались открытыми. Сессии, которые работают сейчас, сюда не входят.</p>
    {failed && <p role="alert" className="unfinished-error">Список не загрузился. <button type="button" onClick={load}>Повторить</button></p>}
    {!answer && !failed && <p role="status">Собираю список…</p>}
    {answer && <UnfinishedList answer={answer} filter={filter} limit={limit} onMore={() => setLimit((value) => value + PAGE_SIZE)} onFilter={(next) => { setFilter(next); setLimit(PAGE_SIZE); }} />}
  </details>;
}
