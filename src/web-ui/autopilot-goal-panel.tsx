import * as React from "react";

type Session = { harness: string; id: string; cwd?: string };
type GoalEvent = { eventId: string; text: string; refs?: Array<{ uri: string; label?: string }>; receivedAt?: string };
type Requirement = { id: string; text: string; sourceEventIds: string[] };
type EvaluationState = { controlEpoch?: number; lastDecision: "continue" | "blocked" | "done-candidate"; lastReason?: string; requirementsStatus: Array<{ id: string; status: "open" | "fulfilled" | "blocked"; evidenceIds: string[] }> };
type GoalSnapshot = {
  armed: boolean; completed: boolean; stopped: boolean; goalRevision: number; controlEpoch: number;
  primaryEvents: GoalEvent[]; requirements: Requirement[]; inputCursor: number; processedInputCursor: number;
  evaluation?: EvaluationState;
};
type GoalState = { available: boolean; goal: GoalSnapshot | null; judge: { model: string; transport: "configured-openai-compatible"; subscription: false } };
type Request = <T>(path: string, init?: RequestInit) => Promise<T>;

export function goalEvaluationIsCurrent(goal: Pick<GoalSnapshot, "controlEpoch">, evaluation?: Pick<EvaluationState, "controlEpoch">): boolean {
  return evaluation !== undefined && (evaluation.controlEpoch === undefined || evaluation.controlEpoch === goal.controlEpoch);
}

export function parseComposerGoal(text: string): string | null {
  const match = /^\/goal(?:\s+([\s\S]*))?$/u.exec(text.trim());
  return match ? (match[1] ?? "") : null;
}

export function AutopilotGoalPanel({ session, request, supported, onChanged, openRequest }: { session: Session; request: Request; supported: boolean; onChanged?: (session: Session) => void; openRequest?: { seed: string } }) {
  const identity = `${session.harness}\0${session.id}\0${session.cwd ?? ""}`;
  const identityRef = React.useRef(identity);
  identityRef.current = identity;
  const [state, setState] = React.useState<GoalState>();
  const [draft, setDraft] = React.useState("");
  const [expanded, setExpanded] = React.useState(false);
  const [refDraft, setRefDraft] = React.useState("");
  const [loading, setLoading] = React.useState(false);
  const [saving, setSaving] = React.useState(false);
  const [error, setError] = React.useState("");
  const attemptRef = React.useRef<{ key: string; inputId: string } | undefined>(undefined);
  const loadIdRef = React.useRef(0);
  const getInFlightRef = React.useRef(false);

  const route = `/api/autopilot/goals/${encodeURIComponent(session.harness)}/${encodeURIComponent(session.id)}?cwd=${encodeURIComponent(session.cwd ?? "")}`;
  const projectRootUrl = session.cwd?.startsWith("/")
    ? new URL(`file://${(`/${session.cwd.split("/").filter(Boolean).map(encodeURIComponent).join("/")}`).replace(/\/+$/u, "")}/`)
    : undefined;
  const resolveRef = (value: string): string | undefined => {
    if (!projectRootUrl) return undefined;
    try {
      const parsed = value.startsWith("file:") ? new URL(value)
        : value.startsWith("/") ? new URL(`file://${value}`)
          : new URL(value, projectRootUrl);
      if (parsed.protocol !== "file:" || (parsed.hostname && parsed.hostname !== "localhost") || parsed.username || parsed.password || parsed.search || parsed.hash) return undefined;
      const rootPath = projectRootUrl.pathname;
      if (!(parsed.pathname === rootPath.slice(0, -1) || parsed.pathname.startsWith(rootPath))) return undefined;
      return parsed.href;
    } catch { return undefined; }
  };
  const refsFor = (text: string) => {
    const refs = new Map<string, { uri: string; label?: string }>();
    const invalid: string[] = [];
    for (const match of text.matchAll(/file:\/\/\/[^\s"'<>]+/gu)) {
      const uri = resolveRef(match[0]);
      if (uri) refs.set(uri, { uri }); else invalid.push(match[0]);
    }
    for (const line of refDraft.split(/\r?\n/u).map(value => value.trim()).filter(Boolean)) {
      const uri = resolveRef(line);
      if (uri) refs.set(uri, { uri }); else invalid.push(line);
    }
    return { refs: [...refs.values()], invalid };
  };
  const load = React.useCallback(async (silent = false) => {
    if (getInFlightRef.current) return;
    getInFlightRef.current = true;
    const loadId = ++loadIdRef.current;
    const capturedIdentity = identity;
    if (!silent) { setLoading(true); setError(""); }
    try {
      const result = await request<GoalState>(route);
      if (identityRef.current !== capturedIdentity) return;
      if (!result.available) { setError("Управление целью недоступно для этой сессии."); return; }
      setState(result);
    } catch (cause) {
      if (identityRef.current === capturedIdentity) setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      if (loadIdRef.current === loadId) {
        getInFlightRef.current = false;
        if (identityRef.current === capturedIdentity) setLoading(false);
      }
    }
  }, [identity, request, route]);

  React.useEffect(() => {
    loadIdRef.current += 1; getInFlightRef.current = false; attemptRef.current = undefined;
    setState(undefined); setDraft(""); setRefDraft(""); setError(""); setSaving(false); setLoading(false);
    if (!supported) { setError("Для удалённой сессии управление целью пока недоступно."); return; }
    void load();
  }, [identity, load, supported]);

  React.useEffect(() => {
    if (!openRequest) return;
    if (openRequest.seed) setDraft(openRequest.seed);
    setExpanded(true);
  }, [openRequest]);

  const goal = state?.goal;
  React.useEffect(() => {
    if (!supported || !goal?.armed || goal.completed) return;
    const timer = window.setInterval(() => { if (!saving) void load(true); }, 7_000);
    return () => window.clearInterval(timer);
  }, [goal?.armed, goal?.completed, identity, load, saving, supported]);

  const mutate = async (action: "arm" | "amend" | "stop" | "resume") => {
    const capturedIdentity = identity;
    setSaving(true); setError("");
    try {
      const parsedRefs = refsFor(draft);
      const refs = parsedRefs.refs;
      const intentKey = `${action}\0${action === "arm" || action === "amend" ? draft : ""}\0${JSON.stringify(refs)}`;
      const inputId = action === "arm" || action === "amend"
        ? (attemptRef.current?.key === intentKey ? attemptRef.current.inputId : crypto.randomUUID())
        : undefined;
      if (inputId) attemptRef.current = { key: intentKey, inputId };
      const body = action === "arm"
        ? { cwd: session.cwd ?? "", action, objective: draft, inputId, refs }
        : action === "amend"
          ? { cwd: session.cwd ?? "", action, text: draft, inputId, refs }
          : { cwd: session.cwd ?? "", action };
      const result = await request<GoalState>(route, { method: "PUT", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
      if (identityRef.current !== capturedIdentity) return;
      if (!result.available) { setError("Управление целью недоступно для этой сессии."); return; }
      if (inputId && attemptRef.current?.inputId === inputId) attemptRef.current = undefined;
      setState(result);
      if (action === "arm" || action === "stop") setExpanded(false);
      if (action === "arm" || action === "amend") { setDraft(""); setRefDraft(""); }
      onChanged?.({ ...session });
    } catch (cause) {
      if (identityRef.current === capturedIdentity) setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      if (identityRef.current === capturedIdentity) setSaving(false);
    }
  };

  const evaluationCurrent = goal ? goalEvaluationIsCurrent(goal, goal.evaluation) : false;
  const status = !goal ? "Цель ещё не сохранена" : goal.completed ? "Завершён по проверке" : goal.stopped ? "Остановлен" : goal.evaluation && !evaluationCurrent && goal.armed ? "Проверяю цель" : evaluationCurrent && goal.evaluation?.lastDecision === "blocked" ? "Не удалось продолжить" : !goal.armed ? "Выключен" : goal.inputCursor !== goal.processedInputCursor ? "Ожидает обработки уточнения" : "В работе";
  const refInput = refsFor(draft);
  const existingRefs = [...new Map((goal?.primaryEvents.flatMap(event => event.refs ?? []) ?? []).map(ref => [ref.uri, ref])).values()];
  const goalTitle = goal?.primaryEvents[0]?.text || "Цель сессии";
  const settable = state?.available === true && !saving && !loading && refInput.invalid.length === 0;
  if ((!goal || goal.stopped) && !expanded) return null;
  return <section className="composer-goal" aria-label="Цель автопилота">
    <div className="composer-goal-row">
      {goal ? <button type="button" className="composer-goal-summary" aria-expanded={expanded} onClick={() => setExpanded(value => !value)}>
        <span className="composer-goal-kicker">Цель · {status}</span>
        <span className="composer-goal-preview">{goalTitle}</span>
        <span aria-hidden="true">{expanded ? "▴" : "▾"}</span>
      </button> : <strong className="composer-goal-kicker">Новая цель</strong>}
      {!goal ? <button type="button" className="composer-goal-close" aria-label="Закрыть черновик цели" disabled={saving} onClick={() => {setExpanded(false); setDraft(""); setRefDraft("");}}>×</button>
        : goal.armed && !goal.completed && !goal.stopped ? <button type="button" className="composer-goal-close" aria-label="Снять активную цель" title="Остановить цель, не сессию" disabled={saving} onClick={() => {
          if (window.confirm("Остановить выполнение цели? Сама сессия останется открытой.")) {
            setExpanded(true);
            void mutate("stop");
          }
        }}>×</button> : expanded ? <button type="button" className="composer-goal-close" aria-label="Свернуть цель" onClick={() => setExpanded(false)}>×</button> : null}
    </div>
    {expanded && <div className="composer-goal-body">
      {loading && !state && <p role="status">Загружаю цель…</p>}
      {goal && <div className="composer-goal-text">{goalTitle}</div>}
      {goal && (goal.primaryEvents.length > 1 || goal.requirements.length > 0) && <details>
        <summary>Уточнения и требования</summary>
        {goal.primaryEvents.length > 1 && <ol>{goal.primaryEvents.slice(1).map(event => <li key={event.eventId}>{event.text}</li>)}</ol>}
        {goal.requirements.length > 0 && <ul>{goal.requirements.map(item => {
          const checked = evaluationCurrent ? goal.evaluation?.requirementsStatus.find(value => value.id === item.id) : undefined;
          return <li key={item.id}>{item.text}{checked && <small>{checked.status === "fulfilled" ? " · подтверждено" : checked.status === "blocked" ? " · заблокировано" : " · открыто"}</small>}</li>;
        })}</ul>}
      </details>}
      {evaluationCurrent && goal?.evaluation?.lastReason && <p role="status">{goal.evaluation.lastReason}</p>}
      {!goal ? <textarea aria-label="Текст цели" autoFocus rows={2} placeholder="Что должно быть сделано?" value={draft} onChange={event => setDraft(event.target.value)} disabled={saving} />
        : goal.armed && !goal.completed && !goal.stopped && <textarea aria-label="Уточнение цели" rows={2} placeholder="Уточнить цель" value={draft} onChange={event => setDraft(event.target.value)} disabled={saving} />}
      {(!goal || (goal.armed && !goal.completed && !goal.stopped) || existingRefs.length > 0) && <details>
        <summary>Дополнительно</summary>
        {(!goal || (goal.armed && !goal.completed && !goal.stopped)) && <label>Файлы для проверки (необязательно)
          <textarea value={refDraft} onChange={event => setRefDraft(event.target.value)} rows={2} placeholder="report.md, по одному пути на строку" disabled={saving} />
        </label>}
        {existingRefs.length > 0 && <small>Прикреплено: {existingRefs.map(ref => ref.uri).join(", ")}</small>}
      </details>}
      {refInput.invalid.length > 0 && <small role="alert">Проверьте пути внутри проекта: {refInput.invalid.join(", ")}</small>}
      <div className="composer-goal-actions">
        {!goal && <button type="button" className="primary-button" disabled={!settable || !draft.trim()} onClick={() => void mutate("arm")}>{saving ? "Сохраняю…" : "Поставить цель"}</button>}
        {goal?.armed && !goal.completed && !goal.stopped && <button type="button" className="quiet-button" disabled={!settable || !draft.trim()} onClick={() => void mutate("amend")}>Добавить уточнение</button>}
        {goal?.stopped && !goal.completed && <button type="button" className="quiet-button" disabled={!settable} onClick={() => void mutate("resume")}>Возобновить цель</button>}
        {error && !goal && <button type="button" className="quiet-button" disabled={loading || saving} onClick={() => void load()}>Повторить</button>}
      </div>
    </div>}
    {error && expanded && <p role="alert" className="composer-goal-error">{error}</p>}
  </section>;
}
