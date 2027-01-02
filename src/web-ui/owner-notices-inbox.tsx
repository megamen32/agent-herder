import * as React from "react";
import { sessionAddress } from "./session-sidebar.js";

type Request = <T>(path: string, init?: RequestInit) => Promise<T>;
type Target = {hostId: string; harness: string; sessionId: string};
type Notice = {id: string; kind: "question" | "finished"; title: string; text: string; at: number; state: string;
  whose: "owner" | "agent" | "unknown"; project?: string | null; options: {label: string; text: string}[]; chosen?: number | null; target?: Target};
type Page = {questions: Notice[]; finished: Notice[]; other: Notice[]};

const two = (n: number) => String(n).padStart(2, "0");
/** «07:01» today, «28.12 07:01» otherwise: chats with one name differ by time. */
const when = (seconds: number) => {
  const at = new Date(seconds * 1000), now = new Date();
  const time = `${two(at.getHours())}:${two(at.getMinutes())}`;
  return at.toDateString() === now.toDateString() ? time : `${two(at.getDate())}.${two(at.getMonth() + 1)} ${time}`;
};
const link = (t?: Target) => t ? "/" + sessionAddress(`${t.harness}:${t.sessionId}`, t.hostId) : undefined;
const head = (n: Notice) => [n.project, when(n.at)].filter(Boolean).join(" · ");

/** Both kinds of the owner's notices under the open questions: «Моя» / «Не моя»
 * for a question of an unknown session, «Закончили» of the last 24 hours with
 * the ways to continue, and «Другие сессии». */
export function OwnerNoticesInbox({request}: {request: Request}) {
  const [page, setPage] = React.useState<Page | null>(null);
  const [said, setSaid] = React.useState<Record<string, string>>({});
  const [sending, setSending] = React.useState<Record<string, boolean>>({});
  const selected = new URLSearchParams(window.location.search).get("notice");
  const refresh = React.useCallback(async () => {
    try {
      const next = await request<Page>("/api/owner-notices", {cache: "no-store"});
      if ([next?.questions, next?.finished, next?.other].every(Array.isArray)) setPage(next);
    } catch { /* notices are optional */ }
  }, [request]);
  React.useEffect(() => {
    void refresh();
    const timer = window.setInterval(() => { if (!document.hidden) void refresh(); }, 15_000);
    return () => window.clearInterval(timer);
  }, [refresh]);
  const post = async (path: string, body: unknown) => request<{ok?: boolean; status?: string; reason?: string; can_choose_again?: boolean}>(path, {method: "POST", body: JSON.stringify(body)});
  const whose = async (n: Notice, mine: boolean) => {
    if (!n.target) return;
    try {
      await post("/api/sessions/label", {...n.target, startedBy: mine ? "owner" : "agent"});
      if (!mine) await post("/api/owner-notices/silence", {id: n.id});
      setSaid(s => ({...s, [n.id]: mine ? "Запомнил: ваша сессия." : "Запомнил: не ваша, больше не побеспокою."}));
    } catch { setSaid(s => ({...s, [n.id]: "Не получилось сохранить, попробуйте ещё раз."})); }
    await refresh();
  };
  const choose = async (n: Notice, index: number) => {
    setSending(s => ({...s, [n.id]: true}));
    setSaid(s => ({...s, [n.id]: "Отправляю…"}));
    try {
      const r = await post("/api/owner-notices/choose", {id: n.id, index});
      const reason = r.reason ? \` (\${r.reason})\` : "";
      const recovery = r.can_choose_again && n.options.length > 1
        ? "Можно выбрать другой вариант или открыть сессию."
        : "Автоматического повтора не будет. Откройте сессию, чтобы проверить результат.";
      const message = r.status === "failed" ? \`Не удалось продолжить сессию\${reason}. \${recovery}\`
        : r.status === "answered" ? "Отправлено в сессию."
        : r.status === "already_closed" ? "Уже отвечено." : "Доставка пока не подтверждена.";
      setSaid(s => ({...s, [n.id]: message}));
    } catch { setSaid(s => ({...s, [n.id]: "Доставка пока не подтверждена."})); }
    await refresh();
    setSending(s => ({...s, [n.id]: false}));
  };
  if (!page) return null;
  const unknown = page.questions.filter(n => n.whose === "unknown" && n.target);
  const card = (n: Notice, buttons: boolean) => <article key={n.id} id={"notice-" + n.id}
    className={`question-card${selected === n.id ? " question-selected" : ""}`}>
    <div className="question-source">{head(n)}</div>
    <h3>{n.title}</h3>
    <p className="question-text">{n.text}</p>
    {link(n.target) && <a className="quiet-button" href={link(n.target)}>Открыть сессию</a>}
    {buttons && n.options.length > 0 && <div className="question-taps">{n.options.map((o, i) =>
      <button type="button" key={i} className="question-tap" disabled={sending[n.id] || n.state !== "open" || (n.chosen != null && n.chosen !== i)} onClick={() => void choose(n, i)}>
        <span>{n.state === "open" && n.chosen === i ? `Проверить доставку: ${o.label}` : o.label}</span><small>{o.text}</small></button>)}</div>}
    {n.chosen != null && <p role="status">Выбрано: {n.options[n.chosen]?.label}</p>}
    {said[n.id] && <p role="status">{said[n.id]}</p>}
  </article>;
  return <div className="owner-notices">
    {unknown.length > 0 && <section aria-label="Чья сессия, неизвестно"><h2>Чья сессия, неизвестно</h2>
      {unknown.map(n => <article key={n.id} className="question-card">
        <div className="question-source">{head(n)}</div><h3>{n.title}</h3>
        <div className="question-taps">
          <button type="button" className="question-tap" onClick={() => void whose(n, true)}>Моя</button>
          <button type="button" className="question-tap" onClick={() => void whose(n, false)}>Не моя</button>
        </div>
        {said[n.id] && <p role="status">{said[n.id]}</p>}
      </article>)}</section>}
    {page.finished.length > 0 && <section aria-label="Закончили"><h2>Закончили</h2>{page.finished.map(n => card(n, true))}</section>}
    {page.other.length > 0 && <section aria-label="Другие сессии"><h2>Другие сессии</h2>{page.other.map(n => card(n, false))}</section>}
  </div>;
}
