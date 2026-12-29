import * as React from "react";

type ScheduledTaskAction = "cancel";
type ScheduledTask = {
  id: string;
  kind: "resume-after";
  state: string;
  harness: string;
  sessionId: string;
  sessionTitle: string | null;
  project: string | null;
  requestId: string | null;
  message: string;
  createdAt: string | null;
  dueAt: string | null;
  lastWakeAt: string | null;
  sequence: number | null;
  reason: string | null;
  overdue: boolean;
  actions: ScheduledTaskAction[];
};
type ScheduledTasksResponse = {
  tasks: ScheduledTask[];
  errors: Array<{ source: string; error: string }>;
};
const scheduledTerminalStates = ["resumed", "cancelled", "complete", "confirmed", "rejected", "failed"];

export function isScheduledTasksResponse(value: unknown): value is ScheduledTasksResponse {
  const result = value as Partial<ScheduledTasksResponse> | null | undefined;
  return Array.isArray(result?.tasks) && Array.isArray(result?.errors);
}

const stateLabels: Record<string, string> = {
  scheduled: "запланировано",
  waiting: "ждёт срока или зависимостей",
  dispatching: "передаётся",
  delivery_unknown: "исход неизвестен",
  blocked: "заблокировано",
  complete: "выключено",
  resumed: "выполнено",
  cancelled: "отменено",
  confirmed: "подтверждено",
  rejected: "отклонено",
  failed: "не удалось выполнить",
  delivery_failed: "ошибка доставки",
  delivery_blocked: "доставка заблокирована",
};

function formatTime(value: string | null): string {
  if (!value) return "не задано";
  const at = Date.parse(value);
  if (!Number.isFinite(at)) return "время не подтверждено";
  return new Intl.DateTimeFormat("ru-RU", { dateStyle: "medium", timeStyle: "short" }).format(at);
}


type ScheduledIdentity = {kind:string;id:string};
export const scheduleKey = (task: ScheduledIdentity): string => JSON.stringify([task.kind, task.id]);
export function isScheduledCancelReceipt(expected: ScheduledIdentity, body: unknown): boolean {
  const task = (body as {task?: Partial<ScheduledTask>} | undefined)?.task;
  return task?.kind === expected.kind && task.id === expected.id && task.state === "cancelled" && Array.isArray(task.actions) && task.actions.length === 0;
}
const scheduledTerminal = (task: {state:string}) => ["cancelled", "confirmed", "rejected", "failed"].includes(task.state);
export function visibleScheduledCancelWarnings(tasks: readonly (ScheduledIdentity & {state:string})[], warnings: ReadonlyMap<string,string>): string[] {
  const terminal = new Set(tasks.filter(scheduledTerminal).map(scheduleKey));
  return [...warnings].filter(([key]) => !terminal.has(key)).map(([, warning]) => warning);
}
export function scheduledTaskName(task: Pick<ScheduledTask, "message" | "state">): string {
  return task.message.trim() || "Продолжить задачу";
}
export function jobTaskName(task: Pick<HerderJob, "kind" | "statusMessage">): string {
  const kind = task.kind.replaceAll(/[._-]+/g, " ").toLocaleLowerCase("ru-RU");
  const description = task.statusMessage?.trim();
  if (description && !/^workflow\s+(completed|suspended|failed|waiting|running)$/iu.test(description)) return description;
  return kind === "workflow" ? "Фоновая задача" : kind.replace(/^./, (letter) => letter.toLocaleUpperCase("ru-RU"));
}
export function visibleCompletedJobs<T extends {state: string; updatedAt: string}>(jobs: readonly T[], all = false): T[] {
  return jobs.filter((job) => ["completed", "failed", "cancelled", "interrupted"].includes(job.state))
    .sort((a, b) => Date.parse(b.updatedAt) - Date.parse(a.updatedAt)).slice(0, all ? undefined : 10);
}
export function visibleScheduledHistory<T extends {state: string; createdAt: string | null; lastWakeAt: string | null}>(tasks: readonly T[], all = false): T[] {
  return tasks.filter((task) => scheduledTerminalStates.includes(task.state))
    .sort((a, b) => Date.parse(b.lastWakeAt || b.createdAt || "") - Date.parse(a.lastWakeAt || a.createdAt || "")).slice(0, all ? undefined : 10);
}
function History<T>({items, render}: {items: T[]; render: (item: T) => React.ReactNode}) {
  const [all, showAll] = React.useState(false);
  return items.length ? <details className="scheduled-history"><summary>Выполнено · {items.length}</summary>
    <div className="rows">{items.slice(0, all ? undefined : 10).map(render)}</div>
    {items.length > 10 && <button className="btn" onClick={() => showAll(!all)}>{all ? "Только последние 10" : "Показать все"}</button>}
  </details> : null;
}
const knownScheduleRefusal = (status: number | undefined, detail: string) => status === 409 && ["schedule_changed", "schedule_not_cancellable"].includes(detail);
export function scheduledCancellationMessage(task: ScheduledIdentity, status: number | undefined, detail: string): string {
  void task;
  return knownScheduleRefusal(status,detail) ? "Задача уже изменилась или не может быть отменена." : "Не удалось подтвердить остановку. Обновите список и проверьте состояние.";
}

export function ScheduledTasksPanel() {
  const [tasks, setTasks] = React.useState<ScheduledTask[]>([]);
  const [errors, setErrors] = React.useState<ScheduledTasksResponse["errors"]>([]);
  const [loading, setLoading] = React.useState(true);
  const [error, setError] = React.useState<string>();
  const [saving, setSaving] = React.useState<string>();
  const [cancelErrors, setCancelErrors] = React.useState<ReadonlyMap<string,string>>(() => new Map());
  const cancelGate = React.useRef(false), readSequence = React.useRef(0);

  const load = React.useCallback(async () => {
    const request = ++readSequence.current; setLoading(true);
    try {
      const response = await fetch("/api/scheduled-tasks", { cache: "no-store", signal: AbortSignal.timeout(15_000) });
      const body = await response.json().catch(() => undefined) as ScheduledTasksResponse | { error?: string } | undefined;
      if (!response.ok) throw new Error("Не удалось прочитать расписание.");
      if (request !== readSequence.current) return;
      if (!isScheduledTasksResponse(body)) throw new Error("Не удалось прочитать расписания: некорректный ответ.");
      const rows = body.tasks;
      setTasks(rows);
      setCancelErrors(current => { const next = new Map(current); for (const task of rows) if (scheduledTerminal(task)) next.delete(scheduleKey(task)); return next; });
      setErrors(body.errors);
      setError(undefined);
    } catch (cause) {
      if (request === readSequence.current) setError("Расписание сейчас недоступно. Попробуйте обновить список.");
    } finally {
      if (request === readSequence.current) setLoading(false);
    }
  }, []);

  React.useEffect(() => {
    void load();
    const timer = window.setInterval(() => void load(), 15_000);
    return () => window.clearInterval(timer);
  }, [load]);

  const control = async (task: ScheduledTask, action: ScheduledTaskAction) => {
    if (cancelGate.current) return;
    cancelGate.current = true;
    const key = scheduleKey(task); setSaving(key);
    const rememberFailure = (status: number | undefined, detail: string) => setCancelErrors(current => {
      // A documented refusal now cannot resolve uncertainty from an earlier attempt.
      if (knownScheduleRefusal(status,detail) && current.has(key)) return current;
      return new Map(current).set(key, `${scheduledTaskName(task)}: ${scheduledCancellationMessage(task,status,detail)}`);
    });
    try {
      const response = await fetch("/api/scheduled-tasks/" + task.kind + "/" + encodeURIComponent(task.id), {
        method: "POST",
        headers: { "content-type": "application/json" },
        signal: AbortSignal.timeout(15_000),
        body: JSON.stringify({ action }),
      });
      const body = await response.json().catch(() => undefined) as { error?: string } | undefined;
      if (!response.ok) { rememberFailure(response.status, typeof body?.error === "string" ? body.error : "Действие над расписанием не подтверждено."); return; }
      if (isScheduledCancelReceipt(task,body)) {
        ++readSequence.current;
        setTasks(current => current.map(row => scheduleKey(row) === key ? {...row,state:"cancelled",actions:[],overdue:false} : row));
        setCancelErrors(current => { const next = new Map(current); next.delete(key); return next; });
      } else rememberFailure(undefined,"Квитанция отмены расписания не подтверждена.");
      await load();
    } catch (cause) {
      rememberFailure(undefined,cause instanceof Error ? cause.message : String(cause));
    } finally {
      cancelGate.current = false; setSaving(undefined);
    }
  };

  const pending = tasks.filter((task) => !scheduledTerminalStates.includes(task.state));
  const history = visibleScheduledHistory(tasks, true);
  return <section className="scheduled-tasks-panel card" aria-labelledby="scheduled-tasks-title">
    <div className="scheduled-tasks-heading">
      <div><h3 id="scheduled-tasks-title">Запустится само</h3></div>
      <button className="quiet-button" disabled={loading} onClick={() => void load()} aria-label="Обновить расписание">{loading ? "Читаю…" : "Обновить"}</button>
    </div>
    {error && <div className="scheduled-tasks-error notice wait" role="alert">{error}</div>}
    {visibleScheduledCancelWarnings(tasks,cancelErrors).map(warning => <div className="scheduled-tasks-warning" role="alert" key={warning}>{warning}</div>)}
    {!error && errors.length > 0 && <div className="notice wait">Не удалось получить часть расписания. Попробуйте обновить список.</div>}
    {loading && tasks.length === 0 && <div className="scheduled-tasks-empty">Загружаю расписание…</div>}
    {!loading && !error && !errors.length && pending.length === 0 && <div className="empty">Нет задач, которые запустятся сами.</div>}
    <div className="rows scheduled-tasks-list">
      {pending.map((task) => {
        const key = scheduleKey(task);
        const due = task.dueAt ? formatTime(task.dueAt) : "после завершения зависимостей";
        return <article className="scheduled-task-card row" key={key}>
          <div className="scheduled-task-head">
            <div className="row-top"><strong>{scheduledTaskName(task)}</strong><span className="state wait">{task.overdue ? "пора запускать" : stateLabels[task.state] || "ожидает запуска"}</span></div>
          </div>
          <p className="row-sub">Следующий запуск: {due}</p>
          <details className="settings-advanced"><summary>Подробности</summary><p>{task.sessionTitle || "Текущая задача"} · {task.harness}{task.project ? ` · ${task.project}` : ""}</p>{task.reason && <p>{task.reason}</p>}<small>{formatTime(task.createdAt)}{task.lastWakeAt ? ` · последний запуск ${formatTime(task.lastWakeAt)}` : ""}</small><code>{task.id}</code></details>
          {task.actions.length > 0 && <div className="scheduled-task-actions">{task.actions.map((action) => <button key={action} className={"danger-button"} disabled={saving !== undefined} onClick={() => void control(task, action)}>{saving === key ? "Сохраняю…" : "Отменить"}</button>)}</div>}
        </article>;
      })}
    </div>
    <History items={history} render={task => <article className="scheduled-task-card row" key={scheduleKey(task)}>
      <div className="row-top"><strong>{scheduledTaskName(task)}</strong><span className="state">{stateLabels[task.state]}</span></div>
      <details className="settings-advanced"><summary>Подробности</summary>{task.reason && <p>{task.reason}</p>}<code>{task.id}</code></details>
      <span className="row-sub">{formatTime(task.lastWakeAt || task.createdAt)}</span>
    </article>} />
  </section>;
}

type HerderJobState = "queued" | "running" | "waiting" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
export type HerderJob = { id: string; kind: string; state: HerderJobState; createdAt: string; updatedAt: string; ownerSessionId?: string; progress?: number; statusMessage?: string; result?: unknown; error?: string; resultRef: string };
const formatSessionAge = (value: string, now: number) => {
  const timestamp = Date.parse(value);
  if (!Number.isFinite(timestamp)) return "";
  const ageMs = Math.max(0, now - timestamp);
  const minute = 60_000;
  const hour = 60 * minute;
  const day = 24 * hour;
  if (ageMs < minute) return "только что";
  if (ageMs < hour) return `${Math.floor(ageMs / minute)} мин`;
  if (ageMs < day) return `${Math.floor(ageMs / hour)} ч`;
  if (ageMs < 2 * day) return "вчера";
  if (ageMs < 31 * day) return `${Math.floor(ageMs / day)} дн`;
  return `${Math.max(1, Math.floor(ageMs / (30 * day)))} мес`;
};
const jobStateLabel = (state: HerderJobState) => ({
  queued: "В очереди",
  running: "Выполняется",
  waiting: "Ожидание",
  cancelling: "Отмена",
  completed: "Завершена",
  failed: "Ошибка",
  cancelled: "Отменена",
  interrupted: "Прервана",
}[state] ?? state);

export function backgroundJobSummary(jobs: readonly Pick<HerderJob, "state">[]) {
  return {
    active: jobs.filter(job => job.state === "queued" || job.state === "running" || job.state === "waiting" || job.state === "cancelling").length,
    failed: jobs.filter(job => job.state === "failed" || job.state === "interrupted").length,
  };
}

export function visibleCancelWarnings(jobs: readonly Pick<HerderJob, "id" | "state">[], warnings: ReadonlyMap<string, string>): string[] {
  const terminal = new Set(jobs.filter(job => ["completed", "failed", "cancelled", "interrupted"].includes(job.state)).map(job => job.id));
  return [...warnings].filter(([id]) => !terminal.has(id)).map(([, warning]) => warning);
}

type JobsApi = <T>(path: string, init?: RequestInit) => Promise<T>;

/** The background operation list remains independent of the selected session and outbox receipts. */
export function useJobs(api: JobsApi) {
  const [jobs, setJobs] = React.useState<HerderJob[]>([]);
  const [jobsLoading, setJobsLoading] = React.useState(false);
  const [jobsReadError, setJobsReadError] = React.useState<string>();
  const [cancelErrors, setCancelErrors] = React.useState<ReadonlyMap<string, string>>(() => new Map());
  const [cancellingJobIds, setCancellingJobIds] = React.useState<ReadonlySet<string>>(() => new Set());
  const pendingCancels = React.useRef(new Set<string>()), request = React.useRef(0);
  const loadJobs = React.useCallback(async () => {
    const id = ++request.current;
    setJobsLoading(true);
    try {
      const result = await api<{ jobs: HerderJob[] }>("/api/jobs?limit=100");
      if (request.current !== id) return;
      setJobs(result.jobs);
      setJobsReadError(undefined);
    } catch (error) {
      if (request.current === id) setJobsReadError(error instanceof Error ? error.message : String(error));
    } finally {
      if (request.current === id) setJobsLoading(false);
    }
  }, [api]);
  React.useEffect(() => {
    void loadJobs();
    const timer = window.setInterval(() => void loadJobs(), 30_000);
    return () => { window.clearInterval(timer); request.current++; };
  }, [loadJobs]);
  const cancelJob = async (jobId: string) => {
    if (pendingCancels.current.has(jobId)) return;
    pendingCancels.current.add(jobId);
    setCancellingJobIds(new Set(pendingCancels.current));
    try {
      try {
        await api(`/api/jobs/${encodeURIComponent(jobId)}/cancel`, { method: "POST", body: JSON.stringify({}) });
        setCancelErrors(current => {
          if (!current.has(jobId)) return current;
          const next = new Map(current); next.delete(jobId); return next;
        });
      } catch (error) {
        const detail = error instanceof Error ? error.message : String(error);
        setCancelErrors(current => new Map(current).set(jobId, `Отмена задачи ${jobId} не подтверждена. Исход неизвестен. ${detail}`));
      }
      await loadJobs();
    } finally { pendingCancels.current.delete(jobId); setCancellingJobIds(new Set(pendingCancels.current)); }
  };
  return {jobs, jobsLoading, jobsError: jobsReadError, cancelWarnings: visibleCancelWarnings(jobs, cancelErrors), cancellingJobIds, loadJobs, cancelJob, activeJobsCount: backgroundJobSummary(jobs).active};
}

export function JobsView({ jobs, loading, error, cancelWarnings = [], cancellingJobIds, onRefresh, onCancel }: {
  jobs: HerderJob[]; loading: boolean; error?: string; cancelWarnings?: readonly string[]; cancellingJobIds: ReadonlySet<string>; onRefresh: () => void; onCancel: (jobId: string) => void;
}) {
  const activeJobs = jobs.filter((job) => ["queued", "running", "waiting"].includes(job.state));
  const completedJobs = visibleCompletedJobs<HerderJob>(jobs, true);
  const renderJob = (job: HerderJob) => {
      const cancellable = job.state === "queued" || job.state === "running" || job.state === "waiting";
      const progress = Math.max(0, Math.min(1, job.progress ?? (job.state === "completed" ? 1 : 0)));
      return <article className={`job-card job-${job.state}`} key={job.id}>
        <div className="job-head"><div><span className={`job-state job-state-${job.state}`}>{jobStateLabel(job.state)}</span><strong>{jobTaskName(job)}</strong></div><time>{formatSessionAge(job.updatedAt, Date.now())}</time></div>
        {cancellable && <div className="job-progress"><span style={{ width: `${progress * 100}%` }} /></div>}
        {job.error && <details className="settings-advanced"><summary>Подробности</summary><p>{job.error}</p><code>{job.id}</code></details>}
        {job.result !== undefined && <details className="job-result"><summary>Результат</summary><pre>{JSON.stringify(job.result, null, 2)}</pre></details>}
        {cancellable && <div className="job-actions"><button className="btn danger" disabled={cancellingJobIds.has(job.id)} onClick={() => onCancel(job.id)}>{cancellingJobIds.has(job.id) ? "Останавливаю…" : "Остановить"}</button></div>}
      </article>;
  };
  return <div className="jobs-scroll"><div className="jobs-page">
    <ScheduledTasksPanel />
    <section className="background-jobs-panel card" aria-labelledby="background-jobs-title">
    <div className="jobs-hero">
      <div><h3 id="background-jobs-title">Идёт сейчас</h3></div>
      <button className="quiet-button" disabled={loading} onClick={onRefresh} aria-label="Обновить фоновые задачи">{loading ? "Обновляю…" : "Обновить"}</button>
    </div>
    {error && <div className="statistics-warning">Не удалось обновить задачи: {error}</div>}
    {cancelWarnings.map(warning => <div className="statistics-warning" key={warning}>{warning}</div>)}
    {loading && jobs.length === 0 && <div className="statistics-loading"><div className="session-loading-orbit"><span /><span /><span /></div><strong>Загружаю задачи…</strong></div>}
    {!loading && !activeJobs.length && <div className="empty">Сейчас нет выполняющихся задач.</div>}
    <div className="jobs-list rows">{activeJobs.map(renderJob)}</div>
    <History items={completedJobs} render={renderJob} />
    </section>
  </div></div>;
}
