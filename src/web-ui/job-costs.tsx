import React from "react";
import {humanModelName, ModelResults, summarizeCostIssues} from "./quota-panel.js";
import { SessionLink, type SessionLinkData } from "./session-link.js";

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
