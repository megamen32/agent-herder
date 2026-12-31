import * as React from "react";
import type { RequestDisk } from "./browse.js";
import { type Machine, diskProblem, nameOf } from "./model.js";

type Address = { host: Machine; path: string };
type Proposal = Address & { reason: string; advice: string };
type Review = { proposals: Proposal[] };
const endpoint = "/api/disks/review";

export function DiskReview({ host, request }: { host: Machine; request: RequestDisk }) {
  const [proposals, setProposals] = React.useState<Proposal[]>();
  const [error, setError] = React.useState<string>();
  const [message, setMessage] = React.useState<string>();
  const [pending, setPending] = React.useState<string>();
  const [attempt, retry] = React.useReducer(n => n + 1, 0);
  const writing = React.useRef(false);
  const query = `${endpoint}?host=${encodeURIComponent(host)}`;
  React.useEffect(() => {
    const controller = new AbortController();
    setError(undefined);
    void request<Review>(query, { signal: controller.signal }).then(data => {
      if (!controller.signal.aborted) setProposals(data.proposals);
    }).catch(error => {
      if (!controller.signal.aborted) setError(diskProblem(error));
    });
    return () => controller.abort();
  }, [attempt, query, request]);

  async function keep(path: string) {
    if (writing.current) return;
    writing.current = true;
    setPending(path);
    setError(undefined);
    setMessage(undefined);
    try {
      const result = await request<{ kept: Address }>(endpoint, {
        method: "PUT", body: JSON.stringify({ host, path }), signal: AbortSignal.timeout(10_000),
      });
      if (result.kept?.host !== host || result.kept.path !== path) throw new Error("invalid receipt");
      setProposals(items => items?.filter(item => item.path !== path));
      setMessage("Папка или файл оставлены.");
    } catch {
      // The write may have arrived: check the resulting list, not another write.
      try {
        const data = await request<Review>(query, { signal: AbortSignal.timeout(10_000) });
        setProposals(data.proposals);
        if (data.proposals.some(item => item.path === path)) {
          setError("Решение не сохранено. Можно попробовать ещё раз.");
        } else {
          setMessage("Это предложение больше не показывается.");
        }
      } catch {
        setProposals(undefined);
        setError("Не удалось проверить решение. Сначала обновите предложения.");
      }
    } finally {
      writing.current = false;
      setPending(undefined);
    }
  }

  return <section className="card disk-review" aria-label="Предложения агентов">
    <h2 className="section-title">Предложения агентов</h2>
    {message && <p className="hint" role="status">{message}</p>}
    {error && <div className="notice wait" role="alert">{error}{" "}
      {!proposals && <button className="btn" type="button" onClick={retry}>Обновить</button>}
    </div>}
    {!proposals && !error && <p className="hint" role="status">Читаем предложения…</p>}
    {proposals && (proposals.length ? <>
      <p className="hint">«Оставить» скрывает и будущие предложения для этого пути на этой машине. Файлы не меняются.</p>
      <ul className="rows">
        {proposals.map(({ path, reason, advice }, index) => <li key={`${path}:${index}`}>
          <div className="row-top">
            <strong title={path}>{nameOf(path)}</strong>
            <button type="button" className="btn" disabled={pending !== undefined} onClick={() => void keep(path)}>
              {pending === path ? "Сохраняем…" : "Оставить"}
            </button>
          </div>
          <div className="row-sub disk-candidate-path">{path}</div>
          <div>{reason}</div>
          <div className="row-sub">{advice}</div>
        </li>)}
      </ul>
    </> : <p className="hint">Нет новых предложений.</p>)}
  </section>;
}
