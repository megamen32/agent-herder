import React from "react";

type Coverage = { inventoryUnavailable?: unknown; unreadProjects?: unknown; unreadSessions?: unknown; sessionsWithShortHistory?: unknown };
export type ClaudeCoverage = {
  account: string;
  state: "unavailable" | "partial" | "complete";
  unreadProjects: number;
  unreadSessions: number;
  shortHistory: number;
};

const count = (value: unknown) =>
  typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : undefined;

/** Turn the existing quota answer into an honest per-account coverage summary. */
export function claudeCoverage(answer: unknown): ClaudeCoverage[] | null {
  if (!answer || typeof answer !== "object" || Array.isArray(answer)) return null;
  const uses = (answer as { accountUse?: unknown }).accountUse;
  if (!uses || typeof uses !== "object" || Array.isArray(uses)) return null;
  return Object.entries(uses).filter(([account]) => account.startsWith("claude-web:")).map(([account, value]) => {
    const coverage = value && typeof value === "object" && !Array.isArray(value)
      ? (value as { coverage?: Coverage }).coverage : undefined;
    const unreadProjects = count(coverage?.unreadProjects);
    const unreadSessions = count(coverage?.unreadSessions);
    const shortHistory = count(coverage?.sessionsWithShortHistory);
    const state = coverage?.inventoryUnavailable !== false || unreadProjects === undefined || unreadSessions === undefined || shortHistory === undefined
      ? "unavailable" : unreadProjects || unreadSessions || shortHistory ? "partial" : "complete";
    return { account, state, unreadProjects: unreadProjects ?? 0, unreadSessions: unreadSessions ?? 0, shortHistory: shortHistory ?? 0 };
  });
}

export function ClaudeCoverageView({ accounts }: { accounts: ClaudeCoverage[] | null | undefined }) {
  return <section className="card">
    <h2 className="section-title">Расход Claude Web: полнота данных</h2>
    {accounts === undefined ? <p role="status">Читаю сведения об аккаунтах Claude Web…</p>
      : accounts === null ? <p role="status">Не удалось прочитать доступность аккаунтов Claude Web. Расход неизвестен.</p>
      : accounts.length === 0 ? <p role="status">Данных об аккаунтах Claude Web пока нет. Расход неизвестен.</p>
      : accounts.map(row => <div key={row.account}>
        <strong>{row.account}</strong>
        {row.state === "unavailable" ? <p role="status">Не удалось прочитать аккаунт и его треды. Расход неизвестен.</p>
          : row.state === "partial" ? <p role="status">Данные неполные:
            {row.unreadProjects > 0 && <> не удалось прочитать проектов: {row.unreadProjects}.</>}
            {row.unreadSessions > 0 && <> не удалось прочитать тредов: {row.unreadSessions}.</>}
            {row.shortHistory > 0 && <> тредов с неполной историей: {row.shortHistory}.</>}
            {" "}Расход не включает недоступные данные.
          </p> : <p>Сбор завершён без отмеченных ошибок. Неохваченные источники указаны в отчёте о расходе.</p>}
      </div>)}
  </section>;
}

/** The owner page reads the existing quota tool over the signed-in panel route. */
export function ClaudeCoveragePanel({ request }: { request: <T>(path: string) => Promise<T> }) {
  const [accounts, setAccounts] = React.useState<ClaudeCoverage[] | null>();
  React.useEffect(() => {
    let active = true;
    request<{ isError?: boolean; structuredContent?: unknown }>("/api/progress?tool=discover_model_quotas&arguments=%7B%7D")
      .then(reply => {
        if (active) setAccounts(reply?.isError ? null : claudeCoverage(reply?.structuredContent));
      }, () => { if (active) setAccounts(null); });
    return () => { active = false; };
  }, [request]);
  return <ClaudeCoverageView accounts={accounts} />;
}
