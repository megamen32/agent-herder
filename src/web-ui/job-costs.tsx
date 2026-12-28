import React from "react";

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
