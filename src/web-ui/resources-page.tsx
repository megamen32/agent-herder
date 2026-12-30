import * as React from "react";

type ResourceRow = {
  resource_ref: string;
  what?: string;
  status?: "running" | "waiting";
  holder?: string;
  waiting?: string;
  since?: number;
  memory?: { expected_gb?: number; taken_gb?: number };
  cores?: { expected?: number; taken?: number };
};
type ResourceResponse = { resources?: ResourceRow[]; warnings?: string[] };
type Request = <T>(path: string, init?: RequestInit) => Promise<T>;

const number = (value: number | undefined, digits = 1): string => typeof value === "number" ? value.toFixed(digits).replace(/\.0$/, "") : "—";
const since = (value: number | undefined): string => typeof value === "number"
  ? new Intl.DateTimeFormat(undefined, { day: "2-digit", month: "2-digit", hour: "2-digit", minute: "2-digit" }).format(new Date(value * 1000))
  : "—";

export function ResourcesPage({ request }: { request: Request }): React.ReactElement {
  const [rows, setRows] = React.useState<ResourceRow[]>([]);
  const [warnings, setWarnings] = React.useState<string[]>([]);
  const [error, setError] = React.useState<string>();
  const load = React.useCallback(async () => {
    try {
      const result = await request<ResourceResponse>("/api/resources");
      setRows(Array.isArray(result.resources) ? result.resources : []);
      setWarnings(Array.isArray(result.warnings) ? result.warnings : []);
      setError(undefined);
    } catch (cause) {
      setError((cause as Error).message);
    }
  }, [request]);
  React.useEffect(() => { void load(); }, [load]);

  return <div className="resources-page">
    <div className="resources-toolbar"><span>Общие ресурсы пастуха: кто работает и кто ждёт.</span><button type="button" className="quiet-button" onClick={() => void load()}>Обновить</button></div>
    {error ? <p role="alert" className="resources-message">Не удалось прочитать ресурсы: {error}</p> : null}
    {warnings.map((warning) => <p role="status" className="resources-message" key={warning}>{warning}</p>)}
    <div className="resources-grid">
      {rows.map((row) => {
        const state = row.status === "running" ? "работает" : row.status === "waiting" ? "ждёт" : "свободен";
        return <article className="resource-card" key={row.resource_ref}>
          <header><div><h2>{row.what || row.resource_ref}</h2><code>{row.resource_ref}</code></div><span className={`resource-state resource-state-${row.status || "free"}`}>{state}</span></header>
          {(row.holder || row.waiting) && <p className="resource-owner">{row.holder ? `Кто работает: ${row.holder}` : `Кто ждёт: ${row.waiting}`}</p>}
          {row.since !== undefined && <p className="resource-since">С {since(row.since)}</p>}
          {row.memory || row.cores ? <dl className="resource-facts">
            {row.memory && <><dt>Память</dt><dd>{number(row.memory.taken_gb)} / {number(row.memory.expected_gb)} ГБ</dd></>}
            {row.cores && <><dt>Ядра</dt><dd>{number(row.cores.taken)} / {number(row.cores.expected)} ожидаемых</dd></>}
          </dl> : null}
        </article>;
      })}
    </div>
    {!error && rows.length === 0 ? <p className="resources-message">Сейчас занятых или зарегистрированных ресурсов нет.</p> : null}
  </div>;
}
