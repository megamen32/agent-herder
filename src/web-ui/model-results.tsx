import React from "react";
import { humanModelName } from "./quota-panel.js";
import "./model-results.css";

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
